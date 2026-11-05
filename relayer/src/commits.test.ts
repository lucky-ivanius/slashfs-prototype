import { env, exports } from "cloudflare:workers";
import { type Hex, getAddress } from "viem";
import { privateKeyToAccount } from "viem/accounts";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { FakeChain } from "./test/fake-chain.ts";
import { bearer, foreignSigningKey } from "./test/sign-in.ts";

const GIB = 1024 ** 3;
const SPONSOR = privateKeyToAccount(env.SPONSOR_PRIVATE_KEY as Hex).address;

// One chain for the whole file: the sponsor wallet's nonce outlives a single test, as it
// does on a real chain.
const chain = new FakeChain({
  rpcUrl: env.ZG_EVM_RPC,
  chainId: Number(env.ZG_CHAIN_ID),
  flow: getAddress(env.ZG_FLOW_CONTRACT),
});

beforeEach(() => {
  vi.stubGlobal("fetch", chain.fetch);
  chain.sent.length = 0;
  chain.refused.length = 0;
  chain.revert = false;
});

afterEach(() => {
  vi.unstubAllGlobals();
});

let users = 0;
/** A Clerk user ID no other test has used, so each test starts with an empty quota. */
function newUser(): string {
  users += 1;
  return `user_test${users}`;
}

function driveId(n: number): Hex {
  return `0x${n.toString(16).padStart(64, "0")}`;
}

function root(n: number): Hex {
  return `0x${(0xa000 + n).toString(16).padStart(64, "0")}`;
}

/** A Pack of `length` bytes described by nodes of the given heights. */
function pack(length: number, heights: number[]) {
  return { length, nodes: heights.map((height, i) => ({ root: root(height * 100 + i), height })) };
}

function commit(body: unknown, authorization?: string): Promise<Response> {
  const headers: Record<string, string> = { "content-type": "application/json" };
  if (authorization !== undefined) {
    headers.authorization = authorization;
  }
  return exports.default.fetch("https://relayer.test/v1/commits", {
    method: "POST",
    headers,
    body: JSON.stringify(body),
  });
}

const oneSmallPack = { driveId: driveId(1), packs: [pack(1000, [2])] };

describe("POST /v1/commits sign-in", () => {
  it("refuses a call with no sign-in token, and sends nothing", async () => {
    const response = await commit(oneSmallPack);

    expect(response.status).toBe(401);
    expect(await response.json()).toMatchObject({ error: "not_signed_in" });
    expect(chain.sent).toEqual([]);
  });

  it.each([
    ["has expired", { expiresIn: -60 }],
    ["was issued to another OAuth application", { clientId: "someone-elses-app" }],
    ["comes from another issuer", { issuer: "https://clerk.elsewhere.test" }],
  ])("refuses a token that %s, and sends nothing", async (_, options) => {
    const response = await commit(oneSmallPack, await bearer(newUser(), options));

    expect(response.status).toBe(401);
    expect(await response.json()).toMatchObject({ error: "not_signed_in" });
    expect(chain.sent).toEqual([]);
  });

  it("refuses a token signed with a key other than the Clerk instance's, and sends nothing", async () => {
    const signingKey = await foreignSigningKey();

    const response = await commit(oneSmallPack, await bearer(newUser(), { signingKey }));

    expect(response.status).toBe(401);
    expect(chain.sent).toEqual([]);
  });
});

describe("POST /v1/commits quota", () => {
  it("charges the sectors in nodes, even when length understates them", async () => {
    // One byte of claimed length, but a node covering 2^20 sectors (256 MiB).
    const response = await commit(
      { driveId: driveId(2), packs: [pack(1, [20])] },
      await bearer(newUser()),
    );

    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({
      usedBytes: 256 * 1024 * 1024,
      quotaBytes: 100 * GIB,
    });
  });

  it("refuses a Commit that would go over 100 GiB, and sends nothing", async () => {
    const user = await bearer(newUser());
    // 2^28 sectors is 64 GiB.
    const first = await commit({ driveId: driveId(3), packs: [pack(1, [28])] }, user);
    expect(first.status).toBe(200);
    chain.sent.length = 0;

    const second = await commit({ driveId: driveId(3), packs: [pack(1, [28])] }, user);

    expect(second.status).toBe(403);
    expect(await second.json()).toMatchObject({
      error: "quota_exceeded",
      usedBytes: 64 * GIB,
      quotaBytes: 100 * GIB,
    });
    expect(chain.sent).toEqual([]);
  });

  it("charges each user separately", async () => {
    const big = { driveId: driveId(4), packs: [pack(1, [28])] };
    expect((await commit(big, await bearer(newUser()))).status).toBe(200);

    const response = await commit(big, await bearer(newUser()));

    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({ usedBytes: 64 * GIB });
  });

  it("refunds the charge when 0G refuses the transaction", async () => {
    const user = await bearer(newUser());
    chain.failNextSend = "insufficient funds for gas * price + value";

    const failed = await commit({ driveId: driveId(5), packs: [pack(1, [10])] }, user);

    expect(failed.status).toBe(502);
    expect(await failed.json()).toMatchObject({ error: "submission_failed" });
    const retried = await commit({ driveId: driveId(5), packs: [pack(1, [10])] }, user);
    expect(await retried.json()).toMatchObject({ usedBytes: 1024 * 256 });
  });

  it("keeps the charge and still answers when the node took the transaction but its reply was lost", async () => {
    const user = await bearer(newUser());
    chain.loseNextSendReply = true;

    const response = await commit({ driveId: driveId(9), packs: [pack(1, [10])] }, user);

    // The transaction landed, so the Commit did too, and it was paid for exactly once.
    expect(response.status).toBe(200);
    const body = (await response.json()) as { txHash: Hex; txSeqs: number[]; usedBytes: number };
    expect(chain.sent).toHaveLength(1);
    expect(body.txHash).toBe(chain.sent[0]!.hash);
    expect(body.txSeqs).toHaveLength(1);
    expect(body.usedBytes).toBe(1024 * 256);
  });

  it("refunds the charge when the transaction reverts", async () => {
    const user = await bearer(newUser());
    chain.revert = true;

    const failed = await commit({ driveId: driveId(6), packs: [pack(1, [10])] }, user);

    expect(failed.status).toBe(502);
    expect(await failed.json()).toMatchObject({ error: "reverted" });
    chain.revert = false;
    const retried = await commit({ driveId: driveId(6), packs: [pack(1, [10])] }, user);
    expect(await retried.json()).toMatchObject({ usedBytes: 1024 * 256 });
  });
});

describe("POST /v1/commits concurrency", () => {
  it("lands ten Commits sent at once by ten users, each with its own nonce", async () => {
    const requests = await Promise.all(
      Array.from({ length: 10 }, async (_, i) =>
        commit({ driveId: driveId(100 + i), packs: [pack(4096, [4])] }, await bearer(newUser())),
      ),
    );

    const responses = await Promise.all(
      requests.map(async (r) => ({
        status: r.status,
        body: (await r.json()) as { txSeqs: number[] },
      })),
    );
    expect(responses.map((r) => r.status)).toEqual(Array(10).fill(200));
    expect(chain.refused).toEqual([]);
    const nonces = chain.sent.map((s) => s.nonce);
    expect(new Set(nonces).size).toBe(10);
    expect(Math.max(...nonces) - Math.min(...nonces)).toBe(9);
    const seqs = responses.flatMap((r) => r.body.txSeqs);
    expect(new Set(seqs).size).toBe(10);
  });

  it("recovers when something else used the sponsor wallet's next nonce", async () => {
    const user = await bearer(newUser());
    // Make sure the Relayer has a nonce in hand, then spend it behind its back.
    expect((await commit({ driveId: driveId(8), packs: [pack(1, [3])] }, user)).status).toBe(200);
    chain.useNonceElsewhere(SPONSOR);
    chain.sent.length = 0;

    const response = await commit({ driveId: driveId(8), packs: [pack(1, [3])] }, user);

    expect(response.status).toBe(200);
    expect(chain.refused).toEqual([expect.stringMatching(/^nonce too low/)]);
    expect(chain.sent).toHaveLength(1);
  });
});

describe("POST /v1/commits request checks", () => {
  it.each([
    ["no driveId", { packs: [pack(1, [0])] }],
    ["a short driveId", { driveId: "0x1234", packs: [pack(1, [0])] }],
    ["no Packs", { driveId: driveId(1), packs: [] }],
    ["a Pack with no nodes", { driveId: driveId(1), packs: [{ length: 1, nodes: [] }] }],
    ["a zero length", { driveId: driveId(1), packs: [pack(0, [0])] }],
    ["heights that do not fall", { driveId: driveId(1), packs: [pack(1, [2, 3])] }],
    ["a height past the limit", { driveId: driveId(1), packs: [pack(1, [41])] }],
  ])("refuses a body with %s, and sends nothing", async (_, body) => {
    const response = await commit(body, await bearer(newUser()));

    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ error: "bad_request" });
    expect(chain.sent).toEqual([]);
  });
});

describe("POST /v1/commits for a signed-in user", () => {
  it("sends every Pack in one batchSubmit and returns the hash and each Pack's sequence number", async () => {
    const drive = driveId(7);
    const packs = [pack(64 * 1024 * 1024, [18]), pack(3 * 256, [1, 0])];

    const response = await commit({ driveId: drive, packs }, await bearer(newUser()));

    expect(response.status).toBe(200);
    const body = (await response.json()) as { txHash: Hex; txSeqs: number[] };
    expect(chain.sent).toHaveLength(1);
    const [sent] = chain.sent;
    expect(body.txHash).toBe(sent!.hash);
    expect(body.txSeqs).toHaveLength(2);
    expect(body.txSeqs[1]).toBe(body.txSeqs[0]! + 1);

    // The Relayer, not the client, sets the tag and the submitter.
    expect(sent!.from).toBe(SPONSOR);
    expect(sent!.submissions.map((s) => s.data.tags)).toEqual([drive, drive]);
    expect(sent!.submissions.map((s) => s.submitter)).toEqual([SPONSOR, SPONSOR]);
    expect(sent!.submissions.map((s) => s.data.length)).toEqual([64n * 1024n * 1024n, 768n]);
    expect(sent!.submissions[1]!.data.nodes).toEqual([
      { root: packs[1]!.nodes[0]!.root, height: 1n },
      { root: packs[1]!.nodes[1]!.root, height: 0n },
    ]);
    // 2^18 + 2 + 1 sectors at the Market's price.
    expect(sent!.value).toBe((262_144n + 3n) * chain.pricePerSector);
  });
});
