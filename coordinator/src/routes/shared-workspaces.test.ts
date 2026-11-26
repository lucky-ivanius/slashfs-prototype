import type { Hex } from "viem";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { FakeClerk } from "../test/clerk.ts";
import { call, driveId, head, personalWorkspace, publicKey, wrappedKey } from "../test/drives.ts";
import { bearer, withClerkJwks } from "../test/sign-in.ts";

// One fake for the whole file: Clerk's client keeps the first `fetch` it is given.
const clerk = new FakeClerk();

beforeEach(() => {
  clerk.reset();
  vi.stubGlobal(
    "fetch",
    withClerkJwks(
      clerk.wrap((input) =>
        Promise.reject(
          new Error(`shared Workspaces call nothing but Clerk: ${new Request(input).url}`),
        ),
      ),
    ),
  );
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

type Account = { userId: string; email: string; authorization: string };

let users = 0;
/**
 * A Clerk user no other test has used, signed up with an email address, and set up with a
 * public key unless `setUp` is false.
 */
async function newAccount(options: { setUp?: boolean } = {}): Promise<Account> {
  users += 1;
  const userId = `user_shared${users}`;
  const email = `shared${users}@example.com`;
  clerk.addUser(userId, email);
  const authorization = await bearer(userId);
  if (options.setUp ?? true) {
    const stored = await call("PUT", "/v1/account/key", {
      authorization,
      body: { publicKey: publicKey(users % 250) },
    });
    expect(stored.status).toBe(200);
  }
  return { userId, email, authorization };
}

/** Stand-in bytes for a Workspace Key sealed to a Member with HPKE. The Coordinator can't open it. */
function sealedKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(80)}`;
}

/** Makes a shared Workspace whose Admin is `admin`, sets it up, and returns its ID. */
async function sharedWorkspace(admin: Account, name = "Acme"): Promise<string> {
  const made = await call("POST", "/v1/workspaces", { ...admin, body: { name } });
  expect(made.status).toBe(201);
  const { workspaceId } = (await made.json()) as { workspaceId: string };
  const setUp = await call("PUT", `/v1/workspaces/${workspaceId}`, {
    ...admin,
    body: { sealedKey: sealedKey(1) },
  });
  expect(setUp.status).toBe(201);
  return workspaceId;
}

/** Adds `member` to the shared Workspace `workspaceId`, as its Admin `admin` does. */
async function addMember(admin: Account, workspaceId: string, member: Account): Promise<void> {
  const found = await call("POST", `/v1/workspaces/${workspaceId}/members/lookup`, {
    ...admin,
    body: { email: member.email },
  });
  expect(found.status).toBe(200);
  const added = await call("PUT", `/v1/workspaces/${workspaceId}/members/${member.userId}`, {
    ...admin,
    body: { generation: 1, sealedKey: sealedKey(2) },
  });
  expect(added.status).toBe(204);
}

let drives = 0;
/** Creates a Drive in `workspaceId`, as `account` does, and returns its ID. */
async function newDrive(account: Account, workspaceId: string): Promise<Hex> {
  drives += 1;
  const id = driveId(0x5a00 + drives);
  const created = await call("POST", "/v1/drives", {
    ...account,
    body: { workspaceId, driveId: id, generation: 1, wrappedKey: wrappedKey(1) },
  });
  expect(created.status).toBe(201);
  return id;
}

async function json(response: Response | Promise<Response>): Promise<unknown> {
  return (await response).json();
}

describe("making a shared Workspace", () => {
  it("makes a Clerk Organization whose Admin is the caller, listed once it is set up", async () => {
    const alice = await newAccount();

    const made = await call("POST", "/v1/workspaces", { ...alice, body: { name: "Acme" } });

    expect(made.status).toBe(201);
    const { workspaceId } = (await made.json()) as { workspaceId: string };
    expect(workspaceId).toMatch(/^org_/);
    const [organization] = clerk.organizations;
    expect(organization?.id).toBe(workspaceId);
    expect(organization?.name).toBe("Acme");
    expect(organization?.members.get(alice.userId)).toBe("org:admin");
    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({ workspaces: [] });

    const setUp = await call("PUT", `/v1/workspaces/${workspaceId}`, {
      ...alice,
      body: { sealedKey: sealedKey(1) },
    });

    const workspace = {
      workspaceId,
      personal: false,
      name: "Acme",
      admin: true,
      generation: 1,
      sealedKey: sealedKey(1),
      previousKeys: [],
      needsGeneration: false,
    };
    expect(setUp.status).toBe(201);
    expect(await setUp.json()).toEqual(workspace);
    expect(await json(call("GET", "/v1/workspaces", alice))).toEqual({
      userId: alice.userId,
      canCreateWorkspaces: true,
      workspaces: [workspace],
    });
  });

  it("is refused while Clerk lets the account create no Organizations, and makes none", async () => {
    const alice = await newAccount();
    clerk.addUser(alice.userId, alice.email, { createOrganizationEnabled: false });

    const made = await call("POST", "/v1/workspaces", { ...alice, body: { name: "Acme" } });

    expect(made.status).toBe(403);
    expect(await made.json()).toMatchObject({ error: "workspaces_off" });
    expect(clerk.organizations).toEqual([]);
    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({
      canCreateWorkspaces: false,
    });
  });

  it("treats a retry of the set-up with the same key as done, and refuses another key", async () => {
    const alice = await newAccount();
    const workspaceId = await sharedWorkspace(alice);

    const retried = await call("PUT", `/v1/workspaces/${workspaceId}`, {
      ...alice,
      body: { sealedKey: sealedKey(1) },
    });
    const other = await call("PUT", `/v1/workspaces/${workspaceId}`, {
      ...alice,
      body: { sealedKey: sealedKey(9) },
    });

    expect(retried.status).toBe(200);
    expect(other.status).toBe(409);
    expect(await other.json()).toMatchObject({ error: "workspace_exists" });
  });

  it("is set up only by one of its Admins", async () => {
    const alice = await newAccount();
    const bob = await newAccount();
    const carol = await newAccount();
    const organization = clerk.addOrganization("Acme", {
      admins: [alice.userId],
      members: [bob.userId],
    });

    const byMember = await call("PUT", `/v1/workspaces/${organization.id}`, {
      ...bob,
      body: { sealedKey: sealedKey(1) },
    });
    const byStranger = await call("PUT", `/v1/workspaces/${organization.id}`, {
      ...carol,
      body: { sealedKey: sealedKey(1) },
    });

    expect(byMember.status).toBe(403);
    expect(await byMember.json()).toMatchObject({ error: "not_admin" });
    expect(byStranger.status).toBe(404);
    expect(await byStranger.json()).toMatchObject({ error: "workspace_not_found" });
  });

  it("refuses a name that can't be a Workspace's", async () => {
    const alice = await newAccount();

    for (const name of ["", " Acme", "a".repeat(65), "Ac\tme", 7]) {
      const made = await call("POST", "/v1/workspaces", { ...alice, body: { name } });
      expect(made.status).toBe(400);
    }
    expect(clerk.organizations).toEqual([]);
  });
});

describe("adding a Member", () => {
  it("finds the account by its email, and lists the Workspace for it with its sealed key", async () => {
    const alice = await newAccount();
    const bob = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    // Bob's answer from Clerk is kept from before he was added.
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({ workspaces: [] });

    const found = await call("POST", `/v1/workspaces/${workspaceId}/members/lookup`, {
      ...alice,
      body: { email: ` ${bob.email.toUpperCase()} ` },
    });

    expect(found.status).toBe(200);
    const { publicKey: bobsKey } = (await found.json()) as { publicKey: Hex };
    expect(await json(call("GET", "/v1/account", bob))).toMatchObject({ publicKey: bobsKey });

    const added = await call("PUT", `/v1/workspaces/${workspaceId}/members/${bob.userId}`, {
      ...alice,
      body: { generation: 1, sealedKey: sealedKey(2) },
    });

    expect(added.status).toBe(204);
    expect(clerk.organizations[0]?.members.get(bob.userId)).toBe("org:member");
    expect(await json(call("GET", "/v1/workspaces", bob))).toEqual({
      userId: bob.userId,
      canCreateWorkspaces: true,
      workspaces: [
        {
          workspaceId,
          personal: false,
          name: "Acme",
          admin: false,
          generation: 1,
          sealedKey: sealedKey(2),
          previousKeys: [],
          needsGeneration: false,
        },
      ],
    });
  });

  it("says when no account has the email, or the account hasn't set slashfs up", async () => {
    const alice = await newAccount();
    const dave = await newAccount({ setUp: false });
    const workspaceId = await sharedWorkspace(alice);

    const nobody = await call("POST", `/v1/workspaces/${workspaceId}/members/lookup`, {
      ...alice,
      body: { email: "nobody@example.com" },
    });
    const notSetUp = await call("POST", `/v1/workspaces/${workspaceId}/members/lookup`, {
      ...alice,
      body: { email: dave.email },
    });
    const addedAnyway = await call("PUT", `/v1/workspaces/${workspaceId}/members/${dave.userId}`, {
      ...alice,
      body: { generation: 1, sealedKey: sealedKey(2) },
    });

    expect(nobody.status).toBe(404);
    expect(await nobody.json()).toMatchObject({ error: "account_not_found" });
    expect(notSetUp.status).toBe(409);
    expect(await notSetUp.json()).toMatchObject({ error: "account_not_set_up" });
    expect(addedAnyway.status).toBe(404);
    expect(clerk.organizations[0]?.members.has(dave.userId)).toBe(false);
  });

  it("is refused to a Member who isn't an Admin, and to anyone outside the Workspace", async () => {
    const alice = await newAccount();
    const bob = await newAccount();
    const carol = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    await addMember(alice, workspaceId, bob);

    for (const [caller, status, error] of [
      [bob, 403, "not_admin"],
      [carol, 404, "workspace_not_found"],
    ] as const) {
      const found = await call("POST", `/v1/workspaces/${workspaceId}/members/lookup`, {
        ...caller,
        body: { email: alice.email },
      });
      const added = await call("PUT", `/v1/workspaces/${workspaceId}/members/${carol.userId}`, {
        ...caller,
        body: { generation: 1, sealedKey: sealedKey(3) },
      });
      expect(found.status).toBe(status);
      expect(await found.json()).toMatchObject({ error });
      expect(added.status).toBe(status);
      expect(await added.json()).toMatchObject({ error });
    }
    expect(clerk.organizations[0]?.members.has(carol.userId)).toBe(false);
  });

  it("refuses a key sealed for another generation, and adds nobody", async () => {
    const alice = await newAccount();
    const bob = await newAccount();
    const workspaceId = await sharedWorkspace(alice);

    const added = await call("PUT", `/v1/workspaces/${workspaceId}/members/${bob.userId}`, {
      ...alice,
      body: { generation: 2, sealedKey: sealedKey(2) },
    });

    expect(added.status).toBe(409);
    expect(await added.json()).toMatchObject({ error: "old_generation" });
    expect(clerk.organizations[0]?.members.has(bob.userId)).toBe(false);
  });

  it("is refused for the caller's personal Workspace, which has no other Members", async () => {
    const alice = await newAccount();
    const bob = await newAccount();

    const found = await call("POST", `/v1/workspaces/${alice.userId}/members/lookup`, {
      ...alice,
      body: { email: bob.email },
    });

    expect(found.status).toBe(404);
    expect(await found.json()).toMatchObject({ error: "workspace_not_found" });
  });
});

describe("the Drives of a shared Workspace", () => {
  it("are read and written by every Member", async () => {
    const alice = await newAccount();
    const bob = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    await addMember(alice, workspaceId, bob);

    const byBob = await newDrive(bob, workspaceId);
    const moved = await call("PUT", `/v1/drives/${byBob}/head`, {
      ...alice,
      body: { expected: null, head: head(42), generation: 1 },
    });

    expect(moved.status).toBe(200);
    const listed = (await json(call("GET", "/v1/drives", bob))) as { drives: unknown[] };
    expect(listed.drives).toEqual([
      expect.objectContaining({ workspaceId, driveId: byBob, head: head(42) }),
    ]);
    expect(await json(call("GET", `/v1/drives/${byBob}`, alice))).toMatchObject({
      head: head(42),
    });
  });

  it("are refused to an account that isn't a Member, as if they didn't exist", async () => {
    const alice = await newAccount();
    const carol = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    const drive = await newDrive(alice, workspaceId);

    const read = await call("GET", `/v1/drives/${drive}`, carol);
    const moved = await call("PUT", `/v1/drives/${drive}/head`, {
      ...carol,
      body: { expected: null, head: head(42), generation: 1 },
    });
    const created = await call("POST", "/v1/drives", {
      ...carol,
      body: { workspaceId, driveId: driveId(0x5aff), generation: 1, wrappedKey: wrappedKey(1) },
    });

    expect(read.status).toBe(404);
    expect(await read.json()).toMatchObject({ error: "drive_not_found" });
    expect(moved.status).toBe(404);
    expect(created.status).toBe(404);
    expect(await created.json()).toMatchObject({ error: "workspace_not_found" });
    expect(await json(call("GET", "/v1/drives", carol))).toMatchObject({ drives: [] });
    expect(await json(call("GET", `/v1/drives/${drive}`, alice))).toMatchObject({ head: null });
  });

  it("aren't reached through an Organization a sign-in token names", async () => {
    const alice = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    const drive = await newDrive(alice, workspaceId);
    const carol = await newAccount();
    const claiming = await bearer(carol.userId, {
      extraClaims: { org_id: workspaceId, org_role: "org:admin" },
    });

    const read = await call("GET", `/v1/drives/${drive}`, { authorization: claiming });

    expect(read.status).toBe(404);
  });
});

describe("the membership cache", () => {
  it("asks Clerk about an account at most once in 5 minutes", async () => {
    const alice = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    const drive = await newDrive(alice, workspaceId);
    const lookups = clerk.membershipLookups;

    await call("GET", "/v1/drives", alice);
    await call("GET", `/v1/drives/${drive}`, alice);
    await call("GET", "/v1/workspaces", alice);
    expect(clerk.membershipLookups).toBe(lookups);

    vi.useFakeTimers({ toFake: ["Date"], now: Date.now() + 5 * 60 * 1000 + 1 });
    await call("GET", "/v1/drives", alice);
    expect(clerk.membershipLookups).toBe(lookups + 1);
  });

  it("lets in a Member added in Clerk's dashboard once the kept answer runs out", async () => {
    const alice = await newAccount();
    const bob = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    const drive = await newDrive(alice, workspaceId);
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(404);

    clerk.organizations[0]?.members.set(bob.userId, "org:member");

    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(404);
    vi.useFakeTimers({ toFake: ["Date"], now: Date.now() + 5 * 60 * 1000 + 1 });
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({
      workspaces: [{ workspaceId, admin: false, sealedKey: null }],
    });
  });

  it("refuses a Member removed in Clerk's dashboard within 5 minutes", async () => {
    const alice = await newAccount();
    const bob = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    await addMember(alice, workspaceId, bob);
    const drive = await newDrive(alice, workspaceId);
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);

    clerk.removeMember(workspaceId, bob.userId);
    vi.useFakeTimers({ toFake: ["Date"], now: Date.now() + 5 * 60 * 1000 + 1 });

    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(404);
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({ workspaces: [] });
  });

  it("answers 502 and shows nothing while Clerk fails", async () => {
    const alice = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    await newDrive(alice, workspaceId);
    vi.useFakeTimers({ toFake: ["Date"], now: Date.now() + 5 * 60 * 1000 + 1 });
    clerk.failWith = 500;

    const listed = await call("GET", "/v1/drives", alice);

    expect(listed.status).toBe(502);
    expect(await listed.json()).toMatchObject({ error: "clerk_failed" });
  });
});

describe("while Clerk is down", () => {
  it("still reads, writes and makes personal Drives, and refuses only shared ones", async () => {
    const alice = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    const shared = await newDrive(alice, workspaceId);
    await personalWorkspace(alice.authorization);
    const personal = await newDrive(alice, alice.userId);
    // Clerk's kept answer runs out, and Clerk fails from now on.
    vi.useFakeTimers({ toFake: ["Date"], now: Date.now() + 5 * 60 * 1000 + 1 });
    clerk.failWith = 500;
    const lookups = clerk.membershipLookups;

    const read = await call("GET", `/v1/drives/${personal}`, alice);
    const moved = await call("PUT", `/v1/drives/${personal}/head`, {
      ...alice,
      body: { expected: null, head: head(42), generation: 1 },
    });
    const made = await call("POST", "/v1/drives", {
      ...alice,
      body: {
        workspaceId: alice.userId,
        driveId: driveId(0x5bff),
        generation: 1,
        wrappedKey: wrappedKey(1),
      },
    });
    const sharedRead = await call("GET", `/v1/drives/${shared}`, alice);

    expect(read.status).toBe(200);
    expect(moved.status).toBe(200);
    expect(made.status).toBe(201);
    expect(sharedRead.status).toBe(502);
    expect(clerk.membershipLookups).toBe(lookups);
  });

  it("still refuses another account's personal Drive, as if it didn't exist", async () => {
    const alice = await newAccount();
    const carol = await newAccount();
    await personalWorkspace(alice.authorization);
    const personal = await newDrive(alice, alice.userId);
    vi.useFakeTimers({ toFake: ["Date"], now: Date.now() + 5 * 60 * 1000 + 1 });

    const read = await call("GET", `/v1/drives/${personal}`, carol);
    const moved = await call("PUT", `/v1/drives/${personal}/head`, {
      ...carol,
      body: { expected: null, head: head(42), generation: 1 },
    });

    expect(read.status).toBe(404);
    expect(moved.status).toBe(404);
  });
});

describe("the Agents of a shared Workspace", () => {
  function agentBody(drive: Hex) {
    return {
      name: "CI sandbox",
      publicKey: publicKey(7),
      drives: [{ driveId: drive, access: "read_write", generation: 1, sealedKey: sealedKey(5) }],
    };
  }

  it("are made by an Admin, with an API key whose subject is the Organization", async () => {
    const alice = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    const drive = await newDrive(alice, workspaceId);

    const made = await call("POST", `/v1/workspaces/${workspaceId}/agents`, {
      ...alice,
      body: agentBody(drive),
    });

    expect(made.status).toBe(201);
    const { apiKey } = (await made.json()) as { apiKey: string };
    expect(clerk.keys[0]).toMatchObject({
      subject: workspaceId,
      claims: { slashfs_workspace_id: workspaceId },
      createdBy: alice.userId,
    });
    const listed = await json(call("GET", "/v1/drives", { authorization: `Bearer ${apiKey}` }));
    expect(listed).toMatchObject({ drives: [{ workspaceId, driveId: drive }] });
  });

  it("can't be listed, made or removed by a Member who isn't an Admin", async () => {
    const alice = await newAccount();
    const bob = await newAccount();
    const workspaceId = await sharedWorkspace(alice);
    await addMember(alice, workspaceId, bob);
    const drive = await newDrive(alice, workspaceId);

    const listed = await call("GET", `/v1/workspaces/${workspaceId}/agents`, bob);
    const made = await call("POST", `/v1/workspaces/${workspaceId}/agents`, {
      ...bob,
      body: agentBody(drive),
    });
    const removed = await call(
      "DELETE",
      `/v1/workspaces/${workspaceId}/agents/0x${"11".repeat(16)}`,
      bob,
    );

    for (const response of [listed, made, removed]) {
      expect(response.status).toBe(403);
      expect(await response.json()).toMatchObject({ error: "not_admin" });
    }
    expect(clerk.keys).toEqual([]);
  });
});
