import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import {
  call,
  createDrive,
  driveId,
  personalWorkspace,
  publicKey,
  wrappedKey,
  wrappedWorkspaceKey,
} from "../test/drives.ts";
import { FakeClerk } from "../test/clerk.ts";
import { bearer, withClerkJwks } from "../test/sign-in.ts";

// One fake for the whole file: Clerk's client keeps the first `fetch` it is given.
const clerk = new FakeClerk();

beforeEach(() => {
  clerk.reset();
  vi.stubGlobal(
    "fetch",
    withClerkJwks(
      clerk.wrap(() => Promise.reject(new Error("the Workspace routes call nothing but Clerk"))),
    ),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

let users = 0;
/** A Clerk user no other test has used, so each test starts with a fresh account. */
async function newUser(): Promise<{ userId: string; authorization: string }> {
  users += 1;
  const userId = `user_workspaces${users}`;
  return { userId, authorization: await bearer(userId) };
}

/** A Drive ID only this file uses. */
function id(n: number): ReturnType<typeof driveId> {
  return driveId(0x9000 + n);
}

async function json(response: Response | Promise<Response>): Promise<unknown> {
  return (await response).json();
}

describe("the account's public key", () => {
  it("is kept at the first sign-in and reads back", async () => {
    const alice = await newUser();
    expect(await json(call("GET", "/v1/account", alice))).toEqual({
      userId: alice.userId,
      publicKey: null,
      devices: 0,
      recoveryKeyCopied: false,
    });

    const stored = await call("PUT", "/v1/account/key", {
      ...alice,
      body: { publicKey: publicKey(1) },
    });

    expect(stored.status).toBe(200);
    const account = {
      userId: alice.userId,
      publicKey: publicKey(1),
      devices: 0,
      recoveryKeyCopied: false,
    };
    expect(await stored.json()).toEqual(account);
    expect(await json(call("GET", "/v1/account", alice))).toEqual(account);
  });

  it("takes the same key again, and refuses another one, keeping the first", async () => {
    const alice = await newUser();
    await call("PUT", "/v1/account/key", { ...alice, body: { publicKey: publicKey(1) } });

    const again = await call("PUT", "/v1/account/key", {
      ...alice,
      body: { publicKey: publicKey(1) },
    });
    const other = await call("PUT", "/v1/account/key", {
      ...alice,
      body: { publicKey: publicKey(2) },
    });

    expect(again.status).toBe(200);
    expect(other.status).toBe(409);
    expect(await other.json()).toMatchObject({ error: "account_key_exists" });
    expect(await json(call("GET", "/v1/account", alice))).toMatchObject({
      publicKey: publicKey(1),
    });
  });

  it("is each account's own", async () => {
    const alice = await newUser();
    const bob = await newUser();
    await call("PUT", "/v1/account/key", { ...alice, body: { publicKey: publicKey(1) } });

    expect(await json(call("GET", "/v1/account", bob))).toMatchObject({ publicKey: null });
  });

  it.each([
    ["no publicKey", {}],
    ["a short publicKey", { publicKey: "0x1234" }],
    ["a publicKey that is not hex", { publicKey: `0x${"zz".repeat(32)}` }],
  ])("refuses a body with %s", async (_, body) => {
    const response = await call("PUT", "/v1/account/key", { ...(await newUser()), body });

    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ error: "bad_request" });
  });
});

describe("the personal Workspace", () => {
  it("doesn't exist until it is set up, then lists at generation 1 with its wrapped key", async () => {
    const alice = await newUser();
    expect(await json(call("GET", "/v1/workspaces", alice))).toEqual({
      userId: alice.userId,
      canCreateWorkspaces: true,
      workspaces: [],
    });

    const created = await call("PUT", "/v1/workspaces/personal", {
      ...alice,
      body: { wrappedKey: wrappedWorkspaceKey(1) },
    });

    const workspace = {
      workspaceId: alice.userId,
      personal: true,
      name: null,
      admin: true,
      generation: 1,
      wrappedKey: wrappedWorkspaceKey(1),
      previousKeys: [],
      needsGeneration: false,
    };
    expect(created.status).toBe(201);
    expect(await created.json()).toEqual(workspace);
    expect(await json(call("GET", "/v1/workspaces", alice))).toEqual({
      userId: alice.userId,
      canCreateWorkspaces: true,
      workspaces: [workspace],
    });
  });

  it("treats a retry with the same key as done, and refuses another key, keeping the first", async () => {
    const alice = await newUser();
    await personalWorkspace(alice.authorization);

    const retried = await call("PUT", "/v1/workspaces/personal", {
      ...alice,
      body: { wrappedKey: wrappedWorkspaceKey(1) },
    });
    const other = await call("PUT", "/v1/workspaces/personal", {
      ...alice,
      body: { wrappedKey: wrappedWorkspaceKey(2) },
    });

    expect(retried.status).toBe(200);
    expect(other.status).toBe(409);
    expect(await other.json()).toMatchObject({ error: "workspace_exists" });
    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({
      workspaces: [{ wrappedKey: wrappedWorkspaceKey(1) }],
    });
  });

  it("is each account's own", async () => {
    const alice = await newUser();
    const bob = await newUser();
    await personalWorkspace(alice.authorization);

    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({ workspaces: [] });
  });

  it.each([
    ["no wrappedKey", {}],
    ["a wrappedKey too short to hold a key", { wrappedKey: `0x${"ab".repeat(71)}` }],
    ["a wrappedKey that is not hex", { wrappedKey: `0x${"zz".repeat(72)}` }],
  ])("refuses a body with %s", async (_, body) => {
    const response = await call("PUT", "/v1/workspaces/personal", { ...(await newUser()), body });

    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ error: "bad_request" });
  });
});

describe("Drives in a Workspace", () => {
  it("are created in the caller's personal Workspace at its generation, and list with it", async () => {
    const alice = await newUser();
    const workspaceId = await personalWorkspace(alice.authorization);

    const created = await call("POST", "/v1/drives", {
      ...alice,
      body: { workspaceId, driveId: id(1), generation: 1, wrappedKey: wrappedKey(1) },
    });

    const drive = {
      workspaceId,
      driveId: id(1),
      generation: 1,
      workspaceGeneration: 1,
      wrappedKey: wrappedKey(1),
      previousKeys: [],
      needsGeneration: false,
      agents: [],
      head: null,
    };
    expect(created.status).toBe(201);
    expect(await created.json()).toEqual(drive);
    expect(await json(call("GET", "/v1/drives", alice))).toEqual({
      userId: alice.userId,
      drives: [drive],
    });
  });

  it("can't be created before the personal Workspace is set up", async () => {
    const alice = await newUser();

    const response = await call("POST", "/v1/drives", {
      ...alice,
      body: { workspaceId: alice.userId, driveId: id(2), generation: 1, wrappedKey: wrappedKey(1) },
    });

    expect(response.status).toBe(404);
    expect(await response.json()).toMatchObject({ error: "workspace_not_found" });
    expect(await json(call("GET", "/v1/drives", alice))).toMatchObject({ drives: [] });
  });

  it("can't be created in another account's Workspace, which answers like one that doesn't exist", async () => {
    const alice = await newUser();
    const bob = await newUser();
    const alices = await personalWorkspace(alice.authorization);
    await personalWorkspace(bob.authorization);

    const response = await call("POST", "/v1/drives", {
      ...bob,
      body: { workspaceId: alices, driveId: id(3), generation: 1, wrappedKey: wrappedKey(1) },
    });

    expect(response.status).toBe(404);
    expect(await response.json()).toMatchObject({ error: "workspace_not_found" });
    expect(await json(call("GET", "/v1/drives", alice))).toMatchObject({ drives: [] });
    // The ID is still free: nothing was made under it.
    await createDrive(alice.authorization, id(3));
  });

  it("refuses a Drive Key wrapped for another generation than the Workspace's", async () => {
    const alice = await newUser();
    const workspaceId = await personalWorkspace(alice.authorization);

    const response = await call("POST", "/v1/drives", {
      ...alice,
      body: { workspaceId, driveId: id(4), generation: 2, wrappedKey: wrappedKey(1) },
    });

    expect(response.status).toBe(409);
    expect(await response.json()).toMatchObject({ error: "old_generation" });
    expect(await json(call("GET", "/v1/drives", alice))).toMatchObject({ drives: [] });
  });

  it("list only through the caller's own Workspaces", async () => {
    const alice = await newUser();
    const bob = await newUser();
    await createDrive(alice.authorization, id(5));
    await createDrive(bob.authorization, id(6));

    const listed = (await json(call("GET", "/v1/drives", bob))) as {
      drives: { driveId: string; workspaceId: string }[];
    };

    expect(listed.drives.map((d) => [d.workspaceId, d.driveId])).toEqual([[bob.userId, id(6)]]);
  });

  it.each([
    ["no workspaceId", { driveId: id(7), generation: 1, wrappedKey: wrappedKey(1) }],
    [
      "an empty workspaceId",
      { workspaceId: "", driveId: id(7), generation: 1, wrappedKey: wrappedKey(1) },
    ],
    ["no generation", { workspaceId: "user_x", driveId: id(7), wrappedKey: wrappedKey(1) }],
    [
      "a generation of 0",
      { workspaceId: "user_x", driveId: id(7), generation: 0, wrappedKey: wrappedKey(1) },
    ],
  ])("refuses a body with %s", async (_, body) => {
    const response = await call("POST", "/v1/drives", { ...(await newUser()), body });

    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ error: "bad_request" });
  });
});

describe("the account and Workspace routes without a sign-in", () => {
  it.each([
    ["GET", "/v1/account"],
    ["PUT", "/v1/account/key"],
    ["PUT", `/v1/account/devices/0x${"ab".repeat(16)}`],
    ["PUT", "/v1/account/recovery-key-copied"],
    ["GET", "/v1/workspaces"],
    ["PUT", "/v1/workspaces/personal"],
  ])("%s %s refuses the call", async (method, path) => {
    const response = await call(method, path, { body: method === "GET" ? undefined : {} });

    expect(response.status).toBe(401);
    expect(await response.json()).toMatchObject({ error: "not_signed_in" });
  });
});
