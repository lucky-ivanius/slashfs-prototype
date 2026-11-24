import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { LEASE_TTL_MS, TAKE_OVER_TTL_MS } from "../durable-objects/drive-state.ts";
import { call, createDrive, driveId, head, holder } from "../test/drives.ts";
import { bearer, withClerkJwks } from "../test/sign-in.ts";

beforeEach(() => {
  vi.stubGlobal(
    "fetch",
    withClerkJwks(() => Promise.reject(new Error("the lease routes call nothing else"))),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

let users = 0;
/** A Clerk user no other test has used, with its user ID and sign-in header. */
async function newUser(): Promise<{ id: string; authorization: string }> {
  users += 1;
  const id = `user_lease${users}`;
  return { id, authorization: await bearer(id) };
}

function claim(authorization: string, id: string, body: unknown): Promise<Response> {
  return call("PUT", `/v1/drives/${id}/lease`, { authorization, body });
}

function release(authorization: string, id: string, by: string): Promise<Response> {
  return call("DELETE", `/v1/drives/${id}/lease/${by}`, { authorization });
}

function moveHead(authorization: string, id: string, body: unknown): Promise<Response> {
  return call("PUT", `/v1/drives/${id}/head`, { authorization, body });
}

describe("PUT /v1/drives/:driveId/lease", () => {
  it("gives a Drive nobody holds to the first device that claims it, with the Head", async () => {
    const alice = await newUser();
    await createDrive(alice.authorization, driveId(100));

    const claimed = await claim(alice.authorization, driveId(100), { holder: holder(1) });

    expect(claimed.status).toBe(200);
    expect(await claimed.json()).toEqual({
      status: "held",
      handOver: false,
      expiresInMs: LEASE_TTL_MS,
      head: null,
    });
  });

  it("tells a second device the Drive is held elsewhere, and only the holder moves the Head", async () => {
    const alice = await newUser();
    await createDrive(alice.authorization, driveId(101));
    await claim(alice.authorization, driveId(101), { holder: holder(1) });

    const second = await claim(alice.authorization, driveId(101), { holder: holder(2) });
    const refused = await moveHead(alice.authorization, driveId(101), {
      holder: holder(2),
      expected: null,
      head: head(5),
    });
    const moved = await moveHead(alice.authorization, driveId(101), {
      holder: holder(1),
      expected: null,
      head: head(5),
    });

    expect(await second.json()).toMatchObject({ status: "elsewhere", head: null });
    expect(refused.status).toBe(409);
    expect(await refused.json()).toMatchObject({ error: "not_lease_holder" });
    expect(moved.status).toBe(200);
  });

  it("hands the lease over on a take-over only once the holder lets go, with its last Head", async () => {
    const alice = await newUser();
    const id = driveId(102);
    await createDrive(alice.authorization, id);
    await claim(alice.authorization, id, { holder: holder(1) });

    const asked = await claim(alice.authorization, id, { holder: holder(2), takeOver: true });
    // The holder sees the request when it next renews, Commits, then lets go.
    const renewed = await claim(alice.authorization, id, { holder: holder(1) });
    await moveHead(alice.authorization, id, { holder: holder(1), expected: null, head: head(9) });
    const released = await release(alice.authorization, id, holder(1));
    const taken = await claim(alice.authorization, id, { holder: holder(2), takeOver: true });
    const stale = await moveHead(alice.authorization, id, {
      holder: holder(1),
      expected: head(9),
      head: head(10),
    });

    expect(await asked.json()).toMatchObject({ status: "waiting" });
    expect(await renewed.json()).toMatchObject({ status: "held", handOver: true });
    expect(await released.json()).toEqual({ status: "handed_over" });
    expect(await taken.json()).toEqual({
      status: "held",
      handOver: false,
      expiresInMs: LEASE_TTL_MS,
      head: head(9),
    });
    expect(stale.status).toBe(409);
    expect(await stale.json()).toMatchObject({ error: "not_lease_holder" });
  });

  it("is free for anyone to claim once its holder releases it with no take-over waiting", async () => {
    const alice = await newUser();
    const id = driveId(103);
    await createDrive(alice.authorization, id);
    await claim(alice.authorization, id, { holder: holder(1) });

    const released = await release(alice.authorization, id, holder(1));
    const claimed = await claim(alice.authorization, id, { holder: holder(2) });

    expect(await released.json()).toEqual({ status: "released" });
    expect(await claimed.json()).toMatchObject({ status: "held" });
  });

  it("changes nothing when a device that does not hold the lease releases it", async () => {
    const alice = await newUser();
    const id = driveId(104);
    await createDrive(alice.authorization, id);
    await claim(alice.authorization, id, { holder: holder(1) });

    const released = await release(alice.authorization, id, holder(2));
    const second = await claim(alice.authorization, id, { holder: holder(2) });

    expect(await released.json()).toEqual({ status: "not_held" });
    expect(await second.json()).toMatchObject({ status: "elsewhere" });
  });

  it.each([
    ["no holder", {}],
    ["a short holder", { holder: "0x1234" }],
    ["a takeOver that is not true or false", { holder: holder(1), takeOver: "yes" }],
  ])("refuses a body with %s", async (_, body) => {
    const alice = await newUser();
    const id = driveId(2000 + users);
    await createDrive(alice.authorization, id);

    const response = await claim(alice.authorization, id, body);

    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ error: "bad_request" });
  });

  it("answers for a Drive another user owns like one that doesn't exist", async () => {
    const alice = await newUser();
    const bob = await newUser();
    const id = driveId(105);
    await createDrive(alice.authorization, id);
    await claim(alice.authorization, id, { holder: holder(1) });

    const claimed = await claim(bob.authorization, id, { holder: holder(2), takeOver: true });
    const released = await release(bob.authorization, id, holder(1));

    expect(claimed.status).toBe(404);
    expect(await claimed.json()).toMatchObject({ error: "drive_not_found" });
    expect(released.status).toBe(404);
    const still = await claim(alice.authorization, id, { holder: holder(1) });
    expect(await still.json()).toMatchObject({ status: "held", handOver: false });
  });

  it.each([
    ["PUT", `/v1/drives/${driveId(106)}/lease`],
    ["DELETE", `/v1/drives/${driveId(106)}/lease/${holder(1)}`],
  ])("%s %s refuses a call without a sign-in", async (method, path) => {
    const response = await call(method, path, {
      body: method === "PUT" ? { holder: holder(1) } : undefined,
    });

    expect(response.status).toBe(401);
  });
});

describe("a Writer Lease over time", () => {
  /**
   * A new Drive's Durable Object, called over RPC as the routes call it, but at a time the
   * test chooses. Devices are `holder(by)`.
   */
  async function drive(n: number) {
    const alice = await newUser();
    await createDrive(alice.authorization, driveId(n));
    // Alice reaches her personal Workspace, whose ID is her user ID.
    const reachable = [alice.id];
    const state = env.DRIVE_STATE.getByName(driveId(n));
    return {
      claim: ({ by, at, takeOver = false }: { by: number; at: number; takeOver?: boolean }) =>
        state.claimLease(reachable, { holder: holder(by), takeOver }, at),
      release: ({ by, at }: { by: number; at: number }) =>
        state.releaseLease(reachable, holder(by), at),
      firstCommit: ({ by, txSeq }: { by: number; txSeq: number }) =>
        state.moveHead(reachable, { holder: holder(by), expected: null, head: head(txSeq) }),
    };
  }

  const t0 = 1_800_000_000_000;

  it("goes to the next device that claims it once its holder stops renewing for 2 minutes", async () => {
    const lease = await drive(110);
    await lease.claim({ by: 1, at: t0 });

    const early = await lease.claim({ by: 2, at: t0 + LEASE_TTL_MS - 1 });
    const late = await lease.claim({ by: 2, at: t0 + LEASE_TTL_MS });

    expect(early).toMatchObject({ outcome: "elsewhere", expiresInMs: 1 });
    expect(late).toMatchObject({ outcome: "held" });
    expect(await lease.firstCommit({ by: 1, txSeq: 1 })).toEqual({ outcome: "not_holder" });
  });

  it("stays with a holder that renews it, however long it is held", async () => {
    const lease = await drive(111);
    await lease.claim({ by: 1, at: t0 });
    await lease.claim({ by: 1, at: t0 + 90_000 });
    await lease.claim({ by: 1, at: t0 + 180_000 });

    const other = await lease.claim({ by: 2, at: t0 + 200_000 });

    expect(other).toMatchObject({ outcome: "elsewhere", expiresInMs: LEASE_TTL_MS - 20_000 });
  });

  it("goes to a device waiting to take it over once the holder stops renewing", async () => {
    const lease = await drive(112);
    await lease.claim({ by: 1, at: t0 });
    await lease.claim({ by: 2, at: t0 + 1_000, takeOver: true });

    // The holder crashed: it never renews, and never hands over.
    const taken = await lease.claim({ by: 2, at: t0 + LEASE_TTL_MS + 1, takeOver: true });

    expect(taken).toMatchObject({ outcome: "held", handOver: false });
  });

  it("lets a holder that expired but that nobody replaced keep it, and Commit", async () => {
    const lease = await drive(113);
    await lease.claim({ by: 1, at: t0 });

    const renewed = await lease.claim({ by: 1, at: t0 + 3 * LEASE_TTL_MS });
    const moved = await lease.firstCommit({ by: 1, txSeq: 3 });

    expect(renewed).toMatchObject({ outcome: "held" });
    expect(moved).toEqual({ outcome: "moved", head: head(3) });
  });

  it("drops a take-over request the waiting device stopped asking for", async () => {
    const lease = await drive(114);
    await lease.claim({ by: 1, at: t0 });
    await lease.claim({ by: 2, at: t0 + 1_000, takeOver: true });

    const lapsed = t0 + 1_000 + TAKE_OVER_TTL_MS;
    const renewed = await lease.claim({ by: 1, at: lapsed });
    const released = await lease.release({ by: 1, at: lapsed });

    expect(renewed).toMatchObject({ outcome: "held", handOver: false });
    expect(released).toEqual({ outcome: "released" });
  });

  it("frees a handed-over lease soon if the device that asked for it has gone", async () => {
    const lease = await drive(115);
    await lease.claim({ by: 1, at: t0 });
    await lease.claim({ by: 2, at: t0 + 1_000, takeOver: true });
    // The device asking pressed Ctrl-C just after this, and never claims again.
    await lease.release({ by: 1, at: t0 + 2_000 });

    const soon = await lease.claim({ by: 3, at: t0 + 1_000 + TAKE_OVER_TTL_MS });

    expect(soon).toMatchObject({ outcome: "held" });
  });

  it("gives the device that took the lease over the full lease once it claims it", async () => {
    const lease = await drive(116);
    await lease.claim({ by: 1, at: t0 });
    await lease.claim({ by: 2, at: t0 + 1_000, takeOver: true });
    await lease.release({ by: 1, at: t0 + 2_000 });

    const taken = await lease.claim({ by: 2, at: t0 + 3_000, takeOver: true });
    const other = await lease.claim({ by: 3, at: t0 + 3_000 + TAKE_OVER_TTL_MS });

    expect(taken).toMatchObject({ outcome: "held", expiresInMs: LEASE_TTL_MS });
    expect(other).toMatchObject({ outcome: "elsewhere" });
  });
});
