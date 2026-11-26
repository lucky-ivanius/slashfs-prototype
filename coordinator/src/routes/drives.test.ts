import type { Hex } from "viem";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { call, createDrive, driveId, head, personalWorkspace, wrappedKey } from "../test/drives.ts";
import { FakeClerk } from "../test/clerk.ts";
import { bearer, withClerkJwks } from "../test/sign-in.ts";

// One fake for the whole file: Clerk's client keeps the first `fetch` it is given.
const clerk = new FakeClerk();

beforeEach(() => {
  clerk.reset();
  vi.stubGlobal(
    "fetch",
    withClerkJwks(
      clerk.wrap(() => Promise.reject(new Error("the Drive routes call nothing but Clerk"))),
    ),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

let users = 0;
/** A Clerk user no other test has used, so each test starts with no Drives. */
async function newUser(): Promise<string> {
  users += 1;
  return bearer(`user_drives${users}`);
}

/** The body that creates Drive `id` in the caller's personal Workspace, at generation 1. */
async function newDrive(authorization: string, id: Hex, key: Hex = wrappedKey(1)) {
  return {
    workspaceId: await personalWorkspace(authorization),
    driveId: id,
    generation: 1,
    workspaceGeneration: 1,
    wrappedKey: key,
  };
}

/** Drive `id` as the Members of `workspaceId` see it. */
function record(workspaceId: string, id: Hex, key: Hex = wrappedKey(1), at: unknown = null) {
  return {
    workspaceId,
    driveId: id,
    generation: 1,
    workspaceGeneration: 1,
    wrappedKey: key,
    previousKeys: [],
    needsGeneration: false,
    agents: [],
    head: at,
  };
}

describe("POST /v1/drives", () => {
  it("creates a Drive with no Head, which then lists for its owner", async () => {
    const alice = await newUser();

    const created = await call("POST", "/v1/drives", {
      authorization: alice,
      body: await newDrive(alice, driveId(1)),
    });

    const userId = `user_drives${users}`;
    expect(created.status).toBe(201);
    expect(await created.json()).toEqual(record(userId, driveId(1)));
    const listed = await call("GET", "/v1/drives", { authorization: alice });
    expect(listed.status).toBe(200);
    expect(await listed.json()).toEqual({ userId, drives: [record(userId, driveId(1))] });
  });

  it("treats a retry with the same body as done, and keeps one Drive", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(2), wrappedKey(2));

    const retried = await call("POST", "/v1/drives", {
      authorization: alice,
      body: await newDrive(alice, driveId(2), wrappedKey(2)),
    });

    expect(retried.status).toBe(200);
    const listed = (await (await call("GET", "/v1/drives", { authorization: alice })).json()) as {
      drives: unknown[];
    };
    expect(listed.drives).toHaveLength(1);
  });

  it("refuses an ID that is already taken, and leaves that Drive as it was", async () => {
    const alice = await newUser();
    const bob = await newUser();
    await createDrive(alice, driveId(3), wrappedKey(3));

    const response = await call("POST", "/v1/drives", {
      authorization: bob,
      body: await newDrive(bob, driveId(3), wrappedKey(4)),
    });

    expect(response.status).toBe(409);
    expect(await response.json()).toMatchObject({ error: "drive_exists" });
    expect(await (await call("GET", "/v1/drives", { authorization: bob })).json()).toMatchObject({
      drives: [],
    });
    expect(
      await (await call("GET", `/v1/drives/${driveId(3)}`, { authorization: alice })).json(),
    ).toMatchObject({ wrappedKey: wrappedKey(3) });
  });

  it("refuses the owner's own ID with another key, and still lists their Drive", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(4), wrappedKey(4));

    const response = await call("POST", "/v1/drives", {
      authorization: alice,
      body: await newDrive(alice, driveId(4), wrappedKey(5)),
    });

    expect(response.status).toBe(409);
    const listed = (await (await call("GET", "/v1/drives", { authorization: alice })).json()) as {
      drives: unknown[];
    };
    expect(listed.drives).toEqual([record(`user_drives${users}`, driveId(4), wrappedKey(4))]);
  });

  it("lists each user's Drives apart", async () => {
    const alice = await newUser();
    const bob = await newUser();
    await createDrive(alice, driveId(5));
    await createDrive(alice, driveId(6));
    await createDrive(bob, driveId(7));

    const listed = (await (await call("GET", "/v1/drives", { authorization: alice })).json()) as {
      drives: { driveId: string }[];
    };

    expect(listed.drives.map((d) => d.driveId)).toEqual([driveId(5), driveId(6)]);
  });

  it.each([
    ["no driveId", { driveId: undefined }],
    ["a short driveId", { driveId: "0x1234" }],
    ["no wrappedKey", { wrappedKey: undefined }],
    ["a wrappedKey too short to hold a key", { wrappedKey: `0x${"ab".repeat(71)}` }],
    ["a wrappedKey over 512 bytes", { wrappedKey: `0x${"ab".repeat(513)}` }],
    ["a wrappedKey that is not hex", { wrappedKey: `0x${"zz".repeat(96)}` }],
  ])("refuses a body with %s", async (_, change) => {
    const authorization = await newUser();
    const body = { ...(await newDrive(authorization, driveId(8))), ...change };

    const response = await call("POST", "/v1/drives", { authorization, body });

    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ error: "bad_request" });
  });
});

/** Moves a Head. Nothing else is needed first: several writers may Commit (ADR-0014). */
function moveHead(authorization: string, id: Hex, body: object): Promise<Response> {
  return call("PUT", `/v1/drives/${id}/head`, { authorization, body });
}

describe("PUT /v1/drives/:driveId/head", () => {
  it("moves the Head from none to the first Commit, then on from there", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(10));

    const first = await moveHead(alice, driveId(10), { expected: null, head: head(41) });
    const second = await moveHead(alice, driveId(10), { expected: head(41), head: head(42) });

    expect(first.status).toBe(200);
    expect(await first.json()).toEqual({ head: head(41) });
    expect(second.status).toBe(200);
    const drive = await call("GET", `/v1/drives/${driveId(10)}`, { authorization: alice });
    expect(await drive.json()).toEqual(
      record(`user_drives${users}`, driveId(10), wrappedKey(1), head(42)),
    );
  });

  it("rejects an update based on an outdated Head, names the current one, and changes nothing", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(11));
    await moveHead(alice, driveId(11), { expected: null, head: head(50) });
    await moveHead(alice, driveId(11), { expected: head(50), head: head(51) });

    // A writer that started from Head 50 lost the race to the Commit that made Head 51.
    const stale = await moveHead(alice, driveId(11), { expected: head(50), head: head(52) });

    expect(stale.status).toBe(409);
    expect(await stale.json()).toMatchObject({ error: "head_moved", head: head(51) });
    const drive = await call("GET", `/v1/drives/${driveId(11)}`, { authorization: alice });
    expect(await drive.json()).toMatchObject({ head: head(51) });
  });

  it("rejects a first Commit when another already moved the Head", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(12));
    await moveHead(alice, driveId(12), { expected: null, head: head(60) });

    const stale = await moveHead(alice, driveId(12), { expected: null, head: head(61) });

    expect(stale.status).toBe(409);
    expect(await stale.json()).toMatchObject({ error: "head_moved", head: head(60) });
  });

  it("lets only one of two Commits from the same Head through", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(13));

    const racing = await Promise.all(
      [70, 71].map((txSeq) => moveHead(alice, driveId(13), { expected: null, head: head(txSeq) })),
    );

    expect(racing.map((r) => r.status).sort((a, b) => a - b)).toEqual([200, 409]);
  });

  it.each([
    ["no expected Head", { head: head(1) }],
    ["no new Head", { expected: null }],
    ["a negative txSeq", { expected: null, head: head(-1) }],
    ["a zero length", { expected: null, head: head(1, 0, 0) }],
    ["a fractional offset", { expected: null, head: head(1, 0.5) }],
  ])("refuses a body with %s", async (_, body) => {
    const alice = await newUser();
    const id = driveId(1000 + users);
    await createDrive(alice, id);

    const response = await moveHead(alice, id, body);

    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ error: "bad_request" });
  });

  it("lets two writers Commit to one Drive, and the one whose swap loses sees the new Head", async () => {
    const userId = `user_drives${(users += 1)}`;
    // Two Macs signed in to one account, each with its own sign-in token.
    const mac1 = await bearer(userId);
    const mac2 = await bearer(userId);
    await createDrive(mac1, driveId(15));
    await moveHead(mac1, driveId(15), { expected: null, head: head(90) });

    const first = await moveHead(mac1, driveId(15), { expected: head(90), head: head(91) });
    const second = await moveHead(mac2, driveId(15), { expected: head(90), head: head(92) });

    expect(first.status).toBe(200);
    expect(second.status).toBe(409);
    expect(await second.json()).toMatchObject({ error: "head_moved", head: head(91) });
    // The loser merges onto Head 91 and tries again.
    const merged = await moveHead(mac2, driveId(15), { expected: head(91), head: head(93) });
    expect(merged.status).toBe(200);
    const drive = await call("GET", `/v1/drives/${driveId(15)}`, { authorization: mac1 });
    expect(await drive.json()).toMatchObject({ head: head(93) });
  });
});

describe("a Drive in another user's Workspace", () => {
  it("can't be read or have its Head moved, and answers like a Drive that doesn't exist", async () => {
    const alice = await newUser();
    const bob = await newUser();
    await createDrive(alice, driveId(20));
    await moveHead(alice, driveId(20), { expected: null, head: head(80) });

    const read = await call("GET", `/v1/drives/${driveId(20)}`, { authorization: bob });
    const moved = await call("PUT", `/v1/drives/${driveId(20)}/head`, {
      authorization: bob,
      body: { expected: head(80), head: head(81) },
    });
    const missing = await call("GET", `/v1/drives/${driveId(21)}`, { authorization: bob });

    expect(read.status).toBe(404);
    expect(moved.status).toBe(404);
    const refusal = await read.json();
    // Word for word what a Drive that doesn't exist gets, but for its ID.
    const absent = (await missing.json()) as { message: string };
    expect(refusal).toEqual({
      error: "drive_not_found",
      message: absent.message.replace(driveId(21), driveId(20)),
    });
    expect(await moved.json()).not.toHaveProperty("head");
    const own = await call("GET", `/v1/drives/${driveId(20)}`, { authorization: alice });
    expect(await own.json()).toMatchObject({ head: head(80) });
  });
});

describe("the Drive routes without a sign-in", () => {
  it.each([
    ["POST", "/v1/drives"],
    ["GET", "/v1/drives"],
    ["GET", `/v1/drives/${driveId(30)}`],
    ["PUT", `/v1/drives/${driveId(30)}/head`],
  ])("%s %s refuses the call", async (method, path) => {
    const response = await call(method, path, { body: method === "GET" ? undefined : {} });

    expect(response.status).toBe(401);
    expect(await response.json()).toMatchObject({ error: "not_signed_in" });
  });
});
