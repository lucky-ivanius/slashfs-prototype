import { env, exports } from "cloudflare:workers";
import { type Hex, getAddress } from "viem";
import { privateKeyToAccount } from "viem/accounts";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { createDrive, driveId } from "../test/drives.ts";
import { FakeChain } from "../test/fake-chain.ts";
import { FakeClerk } from "../test/clerk.ts";
import { bearer, foreignSigningKey, withClerkJwks } from "../test/sign-in.ts";

const GIB = 1024 ** 3;
const SPONSOR = privateKeyToAccount(env.SPONSOR_PRIVATE_KEY as Hex).address;

// One chain for the whole file: the sponsor wallet's nonce outlives a single test, as it
// does on a real chain.
const chain = new FakeChain({
  rpcUrl: env.ZG_EVM_RPC,
  chainId: Number(env.ZG_CHAIN_ID),
  flow: getAddress(env.ZG_FLOW_CONTRACT),
});

// One fake for the whole file: Clerk's client keeps the first `fetch` it is given.
const clerk = new FakeClerk();

beforeEach(() => {
  clerk.reset();
  vi.stubGlobal("fetch", withClerkJwks(clerk.wrap(chain.fetch)));
  chain.sent.length = 0;
  chain.refused.length = 0;
  chain.revert = false;
});

afterEach(() => {
  vi.unstubAllGlobals();
});

let users = 0;
/** A Clerk user ID no other test has used, so each test counts uploaded bytes from zero. */
function newUser(): string {
  users += 1;
  return `user_test${users}`;
}

/** A new user's sign-in, and a Drive they own that no other test uses. */
async function newOwner(): Promise<{ user: string; drive: Hex }> {
  const userId = newUser();
  const drive = driveId(0x1000 + users);
  const user = await bearer(userId);
  await createDrive(user, drive);
  return { user, drive };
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
  return exports.default.fetch("https://coordinator.test/v1/commits", {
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

describe("POST /v1/commits ownership", () => {
  it("refuses a Commit to another user's Drive, and sends and counts nothing", async () => {
    const alice = await newOwner();
    const bob = await bearer(newUser());

    const response = await commit({ driveId: alice.drive, packs: [pack(1, [10])] }, bob);

    expect(response.status).toBe(404);
    expect(await response.json()).toMatchObject({ error: "drive_not_found" });
    expect(chain.sent).toEqual([]);
    // Bob's count is untouched: his first Commit to his own Drive counts from zero.
    const own = driveId(0x5000 + users);
    await createDrive(bob, own);
    const counted = await commit({ driveId: own, packs: [pack(1, [10])] }, bob);
    expect(await counted.json()).toMatchObject({ usedBytes: 1024 * 256 });
  });

  it("refuses a Commit to a Drive that doesn't exist, and sends nothing", async () => {
    const response = await commit(
      { driveId: driveId(0xdead), packs: [pack(1, [10])] },
      await bearer(newUser()),
    );

    expect(response.status).toBe(404);
    expect(chain.sent).toEqual([]);
  });
});

describe("POST /v1/commits uploaded bytes", () => {
  it("counts the sectors in nodes, even when length understates them", async () => {
    const { user, drive } = await newOwner();

    // One byte of claimed length, but a node covering 2^20 sectors (256 MiB).
    const response = await commit({ driveId: drive, packs: [pack(1, [20])] }, user);

    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({ usedBytes: 256 * 1024 * 1024 });
  });

  it("lands a Commit that takes an account past 100 GiB, and keeps counting", async () => {
    const { user, drive } = await newOwner();
    // 2^28 sectors is 64 GiB.
    const first = await commit({ driveId: drive, packs: [pack(1, [28])] }, user);
    expect(first.status).toBe(200);
    chain.sent.length = 0;

    const second = await commit({ driveId: drive, packs: [pack(1, [28])] }, user);

    expect(second.status).toBe(200);
    expect(await second.json()).toMatchObject({ usedBytes: 128 * GIB });
    expect(chain.sent).toHaveLength(1);
  });

  it("counts each user separately", async () => {
    const alice = await newOwner();
    const bob = await newOwner();
    const big = [pack(1, [28])];
    expect((await commit({ driveId: alice.drive, packs: big }, alice.user)).status).toBe(200);

    const response = await commit({ driveId: bob.drive, packs: big }, bob.user);

    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({ usedBytes: 64 * GIB });
  });

  it("doesn't count a Commit whose transaction 0G refuses", async () => {
    const { user, drive } = await newOwner();
    chain.failNextSend = "insufficient funds for gas * price + value";

    const failed = await commit({ driveId: drive, packs: [pack(1, [10])] }, user);

    expect(failed.status).toBe(502);
    expect(await failed.json()).toMatchObject({ error: "submission_failed" });
    const retried = await commit({ driveId: drive, packs: [pack(1, [10])] }, user);
    expect(await retried.json()).toMatchObject({ usedBytes: 1024 * 256 });
  });

  it("counts once and still answers when the node took the transaction but its reply was lost", async () => {
    const { user, drive } = await newOwner();
    chain.loseNextSendReply = true;

    const response = await commit({ driveId: drive, packs: [pack(1, [10])] }, user);

    // The transaction landed, so the Commit did too, and it was paid for exactly once.
    expect(response.status).toBe(200);
    const body = (await response.json()) as { txHash: Hex; txSeqs: number[]; usedBytes: number };
    expect(chain.sent).toHaveLength(1);
    expect(body.txHash).toBe(chain.sent[0]!.hash);
    expect(body.txSeqs).toHaveLength(1);
    expect(body.usedBytes).toBe(1024 * 256);
  });

  it("doesn't count a Commit whose transaction reverts", async () => {
    const { user, drive } = await newOwner();
    chain.revert = true;

    const failed = await commit({ driveId: drive, packs: [pack(1, [10])] }, user);

    expect(failed.status).toBe(502);
    expect(await failed.json()).toMatchObject({ error: "reverted" });
    chain.revert = false;
    const retried = await commit({ driveId: drive, packs: [pack(1, [10])] }, user);
    expect(await retried.json()).toMatchObject({ usedBytes: 1024 * 256 });
  });
});

describe("POST /v1/commits concurrency", () => {
  it("lands ten Commits sent at once by ten users, each with its own nonce", async () => {
    const owners = await Promise.all(Array.from({ length: 10 }, () => newOwner()));
    const requests = await Promise.all(
      owners.map(({ user, drive }) => commit({ driveId: drive, packs: [pack(4096, [4])] }, user)),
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
    const { user, drive } = await newOwner();
    // Make sure the Coordinator has a nonce in hand, then spend it behind its back.
    expect((await commit({ driveId: drive, packs: [pack(1, [3])] }, user)).status).toBe(200);
    chain.useNonceElsewhere(SPONSOR);
    chain.sent.length = 0;

    const response = await commit({ driveId: drive, packs: [pack(1, [3])] }, user);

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
    const { user, drive } = await newOwner();
    const packs = [pack(64 * 1024 * 1024, [18]), pack(3 * 256, [1, 0])];

    const response = await commit({ driveId: drive, packs }, user);

    expect(response.status).toBe(200);
    const body = (await response.json()) as { txHash: Hex; txSeqs: number[] };
    expect(chain.sent).toHaveLength(1);
    const [sent] = chain.sent;
    expect(body.txHash).toBe(sent!.hash);
    expect(body.txSeqs).toHaveLength(2);
    expect(body.txSeqs[1]).toBe(body.txSeqs[0]! + 1);

    // The Coordinator, not the client, sets the tag and the submitter.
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
