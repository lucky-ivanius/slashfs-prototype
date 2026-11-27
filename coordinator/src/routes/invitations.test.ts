import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { ACCEPTING_USER, FakeClerk } from "../test/clerk.ts";
import { call, head } from "../test/drives.ts";
import { withClerkJwks } from "../test/sign-in.ts";
import { membershipCreated, sendWebhook } from "../test/webhooks.ts";
import {
  accept,
  addMember,
  invite,
  newAccount,
  newDrive,
  sealTo,
  sealedWorkspaceKey,
  sharedWorkspace,
} from "../test/workspaces.ts";

// One fake for the whole file: Clerk's client keeps the first `fetch` it is given.
const clerk = new FakeClerk();

beforeEach(() => {
  clerk.reset();
  vi.stubGlobal(
    "fetch",
    withClerkJwks(
      clerk.wrap((input) =>
        Promise.reject(new Error(`invitations call nothing but Clerk: ${new Request(input).url}`)),
      ),
    ),
  );
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function json(response: Response | Promise<Response>): Promise<unknown> {
  return (await response).json();
}

/** Alice, an Admin called "Alice Admin", and her shared Workspace "Acme". */
async function admin() {
  const alice = await newAccount(clerk, "inviter", {
    user: { firstName: "Alice", lastName: "Admin" },
  });
  const workspaceId = await sharedWorkspace(alice);
  return { alice, workspaceId };
}

describe("inviting an email address", () => {
  it("answers the same for an email with no account, one not set up, and one set up", async () => {
    const { alice, workspaceId } = await admin();
    const notSetUp = await newAccount(clerk, "invitee", { setUp: false });
    const setUp = await newAccount(clerk, "invitee");

    const answers = await Promise.all(
      ["nobody@example.com", notSetUp.email, setUp.email].map(async (email) => {
        const response = await call("POST", `/v1/workspaces/${workspaceId}/invitations`, {
          ...alice,
          body: { email },
        });
        return { status: response.status, body: await response.text() };
      }),
    );

    expect(answers).toEqual([
      { status: 204, body: "" },
      { status: 204, body: "" },
      { status: 204, body: "" },
    ]);
    // Clerk holds each one, and nobody joins without accepting.
    expect(clerk.invitationsTo(workspaceId).map((i) => i.email)).toEqual([
      "nobody@example.com",
      notSetUp.email,
      setUp.email,
    ]);
    expect([...(clerk.organizations[0]?.members.keys() ?? [])]).toEqual([alice.userId]);
  });

  it("answers the same again for an email invited already, or one that is a Member", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    const carol = await newAccount(clerk, "invitee");
    await addMember(alice, workspaceId, carol);
    await invite(alice, workspaceId, bob.email);

    for (const email of [bob.email, carol.email]) {
      const again = await call("POST", `/v1/workspaces/${workspaceId}/invitations`, {
        ...alice,
        body: { email },
      });
      expect(again.status).toBe(204);
    }
    expect(clerk.invitationsTo(workspaceId).map((i) => i.email)).toEqual([bob.email]);
  });

  it("is refused to a Member who isn't an Admin, to anyone outside, and for a personal Workspace", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    const carol = await newAccount(clerk, "invitee");
    await addMember(alice, workspaceId, bob);

    for (const [caller, path, status, error] of [
      [bob, workspaceId, 403, "not_admin"],
      [carol, workspaceId, 404, "workspace_not_found"],
      [alice, alice.userId, 404, "workspace_not_found"],
    ] as const) {
      const invited = await call("POST", `/v1/workspaces/${path}/invitations`, {
        ...caller,
        body: { email: "someone@example.com" },
      });
      expect(invited.status).toBe(status);
      expect(await invited.json()).toMatchObject({ error });
    }
  });

  it("refuses what can't be an email address", async () => {
    const { alice, workspaceId } = await admin();

    for (const email of ["", "bob", "bob@", "@example.com", "a@b@c", "bob @example.com", 7]) {
      const invited = await call("POST", `/v1/workspaces/${workspaceId}/invitations`, {
        ...alice,
        body: { email },
      });
      expect(invited.status).toBe(400);
    }
  });
});

describe("an invitation", () => {
  it("shows the invitee the Workspace's name and who invited them, and nothing else", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    const drive = await newDrive(alice, workspaceId);

    await invite(alice, workspaceId, ` ${bob.email.toUpperCase()} `);

    const listed = (await json(call("GET", "/v1/invitations", bob))) as {
      invitations: { invitedAt: number }[];
    };
    expect(listed).toEqual({
      invitations: [
        {
          workspaceId,
          name: "Acme",
          invitedBy: { userId: alice.userId, name: "Alice Admin" },
          invitedAt: expect.any(Number),
          acceptUrl: expect.stringMatching(/^https:\/\//),
        },
      ],
    });
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({ workspaces: [] });
    expect(await json(call("GET", "/v1/drives", bob))).toMatchObject({ drives: [] });
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(404);
  });

  it("names the inviter by their email when Clerk has no name for them", async () => {
    const alice = await newAccount(clerk, "inviter");
    const workspaceId = await sharedWorkspace(alice);
    const bob = await newAccount(clerk, "invitee");

    await invite(alice, workspaceId, bob.email);

    expect(await json(call("GET", "/v1/invitations", bob))).toMatchObject({
      invitations: [{ invitedBy: { userId: alice.userId, name: alice.email } }],
    });
  });

  it("shows only to an account with that email verified", async () => {
    const { alice, workspaceId } = await admin();
    const unverified = await newAccount(clerk, "invitee", { user: { emailVerified: false } });
    const other = await newAccount(clerk, "invitee");

    await invite(alice, workspaceId, unverified.email);

    const [invitation] = clerk.invitationsTo(workspaceId);
    for (const account of [unverified, other]) {
      expect(await json(call("GET", "/v1/invitations", account))).toEqual({ invitations: [] });
      const opened = await fetch(
        `https://accounts.clerk.test/accept-invitation?ticket=${invitation?.id}`,
        {
          headers: { [ACCEPTING_USER]: account.userId },
        },
      );
      expect(opened.status).toBe(400);
    }
    expect(clerk.organizations[0]?.members.has(unverified.userId)).toBe(false);
  });

  it("is gone once declined, and adds nobody", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    await invite(alice, workspaceId, bob.email);

    const declined = await call("DELETE", `/v1/invitations/${workspaceId}`, bob);

    expect(declined.status).toBe(204);
    expect(clerk.invitationsTo(workspaceId)).toEqual([]);
    expect(await json(call("GET", "/v1/invitations", bob))).toEqual({ invitations: [] });
    const [revoked] = clerk.invitationsTo(workspaceId, "revoked");
    const opened = await fetch(
      `https://accounts.clerk.test/accept-invitation?ticket=${revoked?.id}`,
      {
        headers: { [ACCEPTING_USER]: bob.userId },
      },
    );
    expect(opened.status).toBe(400);
    expect(clerk.organizations[0]?.members.has(bob.userId)).toBe(false);
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({ workspaces: [] });
    const again = await call("DELETE", `/v1/invitations/${workspaceId}`, bob);
    expect(again.status).toBe(204);
  });

  it("lets an account that hasn't set slashfs up accept, and waits for its public key", async () => {
    const { alice, workspaceId } = await admin();
    const dave = await newAccount(clerk, "invitee", { setUp: false });
    await invite(alice, workspaceId, dave.email);

    await accept(dave, workspaceId);

    expect(clerk.organizations[0]?.members.get(dave.userId)).toBe("org:member");
    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({
      workspaces: [{ newMembers: [] }],
    });
    const stored = await call("PUT", "/v1/account/key", {
      ...dave,
      body: { publicKey: dave.publicKey },
    });
    expect(stored.status).toBe(200);
    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({
      workspaces: [{ newMembers: [{ userId: dave.userId }] }],
    });
  });
});

describe("accepting an invitation", () => {
  it("in Clerk makes the account a Member, who waits for an Admin to seal the Workspace Key", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    await invite(alice, workspaceId, bob.email);
    // Bob's answer from Clerk is kept from before he accepted; Clerk's webhook drops it.
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({ workspaces: [] });

    await accept(bob, workspaceId);

    expect(clerk.organizations[0]?.members.get(bob.userId)).toBe("org:member");
    expect(clerk.invitationsTo(workspaceId)).toEqual([]);
    expect(await json(call("GET", "/v1/invitations", bob))).toEqual({ invitations: [] });
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({
      workspaces: [{ workspaceId, admin: false, sealedKey: null }],
    });
    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({
      workspaces: [{ workspaceId, newMembers: [{ userId: bob.userId, publicKey: bob.publicKey }] }],
    });
  });

  it("lists new Members to Admins only", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    const carol = await newAccount(clerk, "invitee");
    await addMember(alice, workspaceId, bob);
    await invite(alice, workspaceId, carol.email);
    await accept(carol, workspaceId);

    const listed = (await json(call("GET", "/v1/workspaces", bob))) as {
      workspaces: Record<string, unknown>[];
    };

    expect(listed.workspaces[0]).not.toHaveProperty("newMembers");
  });

  it("lets an Admin seal the Workspace Key to the new Member, who then writes its Drives", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    const drive = await newDrive(alice, workspaceId);
    await invite(alice, workspaceId, bob.email);
    await accept(bob, workspaceId);

    const sealed = await sealTo(alice, workspaceId, bob);

    expect(sealed.status).toBe(204);
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({
      workspaces: [{ workspaceId, sealedKey: sealedWorkspaceKey(2) }],
    });
    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({
      workspaces: [{ workspaceId, newMembers: [] }],
    });
    const moved = await call("PUT", `/v1/drives/${drive}/head`, {
      ...bob,
      body: { expected: null, head: head(42), generation: 1 },
    });
    expect(moved.status).toBe(200);
  });

  it("keeps the first Admin's seal when two Admins' apps seal at once", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    await invite(alice, workspaceId, bob.email);
    await accept(bob, workspaceId);

    const first = await sealTo(alice, workspaceId, bob, 1, sealedWorkspaceKey(2));
    const second = await sealTo(alice, workspaceId, bob, 1, sealedWorkspaceKey(3));

    expect(first.status).toBe(204);
    expect(second.status).toBe(204);
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({
      workspaces: [{ sealedKey: sealedWorkspaceKey(2) }],
    });
  });

  it("refuses a seal for another generation, or to an account Clerk doesn't count", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    const carol = await newAccount(clerk, "invitee");
    await invite(alice, workspaceId, bob.email);
    await accept(bob, workspaceId);
    await invite(alice, workspaceId, carol.email);

    const oldGeneration = await sealTo(alice, workspaceId, bob, 2);
    const notAMember = await sealTo(alice, workspaceId, carol);

    expect(oldGeneration.status).toBe(409);
    expect(await oldGeneration.json()).toMatchObject({ error: "old_generation" });
    expect(notAMember.status).toBe(404);
    expect(await notAMember.json()).toMatchObject({ error: "member_not_found" });
    expect(await json(call("GET", "/v1/workspaces", carol))).toMatchObject({ workspaces: [] });
  });

  it("refuses a seal from a Member who isn't an Admin", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    const carol = await newAccount(clerk, "invitee");
    await addMember(alice, workspaceId, bob);
    await invite(alice, workspaceId, carol.email);
    await accept(carol, workspaceId);

    const sealed = await sealTo(bob, workspaceId, carol);

    expect(sealed.status).toBe(403);
    expect(await sealed.json()).toMatchObject({ error: "not_admin" });
  });
});

describe("an invitation sent from Clerk's dashboard", () => {
  it("shows with the Workspace's name and nobody as its sender, and can be accepted", async () => {
    const { workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    clerk.invite(workspaceId, bob.email);

    expect(await json(call("GET", "/v1/invitations", bob))).toEqual({
      invitations: [
        {
          workspaceId,
          name: "Acme",
          invitedBy: null,
          invitedAt: expect.any(Number),
          acceptUrl: expect.any(String),
        },
      ],
    });
    await accept(bob, workspaceId);

    expect(clerk.organizations[0]?.members.get(bob.userId)).toBe("org:member");
  });
});

describe("a Member added in Clerk's dashboard", () => {
  it("waits for the Workspace Key once their app lists the Workspace", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    clerk.organizations[0]?.members.set(bob.userId, "org:member");

    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({
      workspaces: [{ workspaceId, sealedKey: null }],
    });

    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({
      workspaces: [{ newMembers: [{ userId: bob.userId }] }],
    });
  });
});

describe("Clerk's organizationMembership.created webhook", () => {
  it("lets a Member who joined reach the Workspace at once, and an Admin seal its key", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");
    await invite(alice, workspaceId, bob.email);
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({ workspaces: [] });
    const [invitation] = clerk.invitationsTo(workspaceId);
    await fetch(`https://accounts.clerk.test/accept-invitation?ticket=${invitation?.id}`, {
      headers: { [ACCEPTING_USER]: bob.userId },
    });
    // Without the webhook, what Clerk said about Bob is kept for 5 minutes.
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({ workspaces: [] });

    const told = await sendWebhook(membershipCreated(workspaceId, bob.userId));

    expect(told.status).toBe(204);
    expect(await json(call("GET", "/v1/workspaces", alice))).toMatchObject({
      workspaces: [{ newMembers: [{ userId: bob.userId }] }],
    });
    expect(await json(call("GET", "/v1/workspaces", bob))).toMatchObject({
      workspaces: [{ workspaceId, sealedKey: null }],
    });
  });
});

describe("adding a Member without their consent", () => {
  it("is gone, with the lookup by email and the Coordinator making Members", async () => {
    const { alice, workspaceId } = await admin();
    const bob = await newAccount(clerk, "invitee");

    const found = await call("POST", `/v1/workspaces/${workspaceId}/members/lookup`, {
      ...alice,
      body: { email: bob.email },
    });
    const added = await call("PUT", `/v1/workspaces/${workspaceId}/members/${bob.userId}`, {
      ...alice,
      body: { generation: 1, sealedKey: sealedWorkspaceKey(2) },
    });

    await invite(alice, workspaceId, bob.email);
    const accepted = await call("POST", `/v1/invitations/${workspaceId}/accept`, bob);

    expect(found.status).toBe(404);
    expect(added.status).toBe(404);
    expect(accepted.status).toBe(404);
    expect(clerk.organizations[0]?.members.has(bob.userId)).toBe(false);
  });
});
