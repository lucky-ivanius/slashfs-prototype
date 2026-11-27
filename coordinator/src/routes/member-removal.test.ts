import { exports } from "cloudflare:workers";
import type { Hex } from "viem";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { FakeClerk } from "../test/clerk.ts";
import { call, head, wrappedKey } from "../test/drives.ts";
import { withClerkJwks } from "../test/sign-in.ts";
import { foreignSecret, membershipDeleted, messageId, sendWebhook } from "../test/webhooks.ts";
import {
  type Account,
  accept,
  addMember,
  invite,
  newAccount,
  newDrive,
  previousWorkspaceKey,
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
        Promise.reject(new Error(`removal calls nothing but Clerk: ${new Request(input).url}`)),
      ),
    ),
  );
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

/** Alice, the Admin, and Bob, a Member, of a shared Workspace with one Drive. */
async function team() {
  const alice = await newAccount(clerk, "removal");
  const bob = await newAccount(clerk, "removal");
  const workspaceId = await sharedWorkspace(alice);
  await addMember(alice, workspaceId, bob);
  const drive = await newDrive(alice, workspaceId);
  return { alice, bob, workspaceId, drive };
}

/** Takes `member` out of the Organization in Clerk's dashboard, which sends the webhook. */
async function removeInClerk(workspaceId: string, member: Account): Promise<Response> {
  clerk.removeMember(workspaceId, member.userId);
  return sendWebhook(membershipDeleted(workspaceId, member.userId));
}

describe("POST /v1/webhooks/clerk", () => {
  it("refuses a removed Member at once, though Clerk's earlier answer is still kept", async () => {
    const { bob, workspaceId, drive } = await team();
    // Bob's membership is now kept for 5 minutes.
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);

    clerk.removeMember(workspaceId, bob.userId);
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);
    const sent = await sendWebhook(membershipDeleted(workspaceId, bob.userId));

    expect(sent.status).toBe(204);
    const read = await call("GET", `/v1/drives/${drive}`, bob);
    expect(read.status).toBe(404);
    expect(await read.json()).toMatchObject({ error: "drive_not_found" });
    const moved = await call("PUT", `/v1/drives/${drive}/head`, {
      ...bob,
      body: { expected: null, head: head(1) },
    });
    expect(moved.status).toBe(404);
    const committed = await call("POST", "/v1/commits", {
      ...bob,
      body: { driveId: drive, packs: [{ length: 256, nodes: [{ root: drive, height: 0 }] }] },
    });
    expect(committed.status).toBe(404);
    const listed = (await (await call("GET", "/v1/workspaces", bob)).json()) as {
      workspaces: { workspaceId: string }[];
    };
    expect(listed.workspaces.map((w) => w.workspaceId)).not.toContain(workspaceId);
  });

  it("refuses a webhook signed with another secret, and changes nothing", async () => {
    const { bob, workspaceId, drive } = await team();
    await call("GET", `/v1/drives/${drive}`, bob);
    clerk.removeMember(workspaceId, bob.userId);

    const sent = await sendWebhook(membershipDeleted(workspaceId, bob.userId), {
      secret: foreignSecret(),
    });

    expect(sent.status).toBe(400);
    expect(await sent.json()).toMatchObject({ error: "bad_webhook" });
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);
  });

  it("refuses a webhook sent more than 5 minutes ago, and changes nothing", async () => {
    const { bob, workspaceId, drive } = await team();
    await call("GET", `/v1/drives/${drive}`, bob);
    clerk.removeMember(workspaceId, bob.userId);

    const sent = await sendWebhook(membershipDeleted(workspaceId, bob.userId), {
      timestamp: Math.floor(Date.now() / 1000) - 6 * 60,
    });

    expect(sent.status).toBe(400);
    expect(await sent.json()).toMatchObject({ error: "bad_webhook" });
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);
  });

  it("refuses a webhook it already took, and changes nothing", async () => {
    const { alice, bob, workspaceId, drive } = await team();
    const id = messageId();
    await removeInClerk(workspaceId, bob);
    // Bob is added back after the removal; the removal sent again must not take him out.
    const removed = await sendWebhook(membershipDeleted(workspaceId, bob.userId), { id });
    expect(removed.status).toBe(204);
    // Alice's app makes the new Workspace Key, then lets Bob back in under it.
    const made = await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...alice,
      body: nextWorkspaceKey(2, [alice]),
    });
    expect(made.status).toBe(200);
    await addMember(alice, workspaceId, bob, 2);
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);

    const replayed = await sendWebhook(membershipDeleted(workspaceId, bob.userId), { id });

    expect(replayed.status).toBe(409);
    expect(await replayed.json()).toMatchObject({ error: "webhook_replayed" });
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);
  });

  it("leaves a Member Clerk counts again by the time their removal arrives", async () => {
    const { alice, bob, workspaceId, drive } = await team();
    await call("GET", `/v1/drives/${drive}`, bob);

    // Clerk still counts Bob, as when he was added back before a late webhook arrived.
    const sent = await sendWebhook(membershipDeleted(workspaceId, bob.userId));

    expect(sent.status).toBe(204);
    expect((await call("GET", `/v1/drives/${drive}`, bob)).status).toBe(200);
    const listed = (await (await call("GET", "/v1/workspaces", alice)).json()) as {
      workspaces: { workspaceId: string; needsGeneration: boolean }[];
    };
    expect(listed.workspaces.find((w) => w.workspaceId === workspaceId)).toMatchObject({
      needsGeneration: false,
    });
    const bobs = (await (await call("GET", "/v1/workspaces", bob)).json()) as {
      workspaces: { workspaceId: string; sealedKey: string | null }[];
    };
    expect(bobs.workspaces.find((w) => w.workspaceId === workspaceId)?.sealedKey).not.toBeNull();
  });

  it("takes other events and does nothing with them", async () => {
    const sent = await sendWebhook({ type: "user.updated", object: "event", data: { id: "x" } });

    expect(sent.status).toBe(204);
  });
});

/** What a Live Sync socket heard, and how it was closed, once it closes. */
type Heard = { messages: unknown[]; closed: Promise<number> };

/** Opens a Live Sync socket on Drive `id` as `account`, and collects what it hears. */
async function listen(account: Account, id: Hex): Promise<Heard> {
  const response = await exports.default.fetch(`https://coordinator.test/v1/drives/${id}/live`, {
    headers: { authorization: account.authorization, upgrade: "websocket" },
  });
  const ws = response.webSocket;
  if (response.status !== 101 || ws === null) {
    throw new Error(`Live Sync was refused: ${response.status} ${await response.text()}`);
  }
  ws.accept();
  const messages: unknown[] = [];
  ws.addEventListener("message", (event) => messages.push(JSON.parse(event.data as string)));
  const closed = new Promise<number>((resolve) =>
    ws.addEventListener("close", (event) => resolve(event.code)),
  );
  return { messages, closed };
}

/** Waits until `heard` has `count` messages, failing the test after a second. */
async function until(heard: Heard, count: number): Promise<void> {
  const giveUp = Date.now() + 1000;
  while (heard.messages.length < count) {
    if (Date.now() > giveUp) {
      throw new Error(`heard only ${JSON.stringify(heard.messages)}`);
    }
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

type Listed = {
  workspaceId: string;
  generation: number;
  sealedKey: Hex | null;
  previousKeys: Hex[];
  needsGeneration: boolean;
  members?: { userId: string; publicKey: Hex }[];
};

/** The Workspace `workspaceId` as `account` lists it. */
async function workspaceOf(account: Account, workspaceId: string): Promise<Listed | undefined> {
  const listed = (await (await call("GET", "/v1/workspaces", account)).json()) as {
    workspaces: Listed[];
  };
  return listed.workspaces.find((w) => w.workspaceId === workspaceId);
}

/** Alice, the Admin, Bob and Carol, Members, of a shared Workspace with one Drive. */
async function team3() {
  const { alice, bob, workspaceId, drive } = await team();
  const carol = await newAccount(clerk, "removal");
  await addMember(alice, workspaceId, carol);
  return { alice, bob, carol, workspaceId, drive };
}

/** The next generation of the Workspace Key, sealed to `members`. */
function nextWorkspaceKey(generation: number, members: Account[]) {
  return {
    generation,
    previousKey: previousWorkspaceKey(generation),
    members: members.map((m, i) => ({ userId: m.userId, sealedKey: sealedWorkspaceKey(10 + i) })),
  };
}

describe("removing a Member", () => {
  it("tells their Live Sync sockets they were removed and closes them, and no one else's", async () => {
    const { alice, bob, workspaceId, drive } = await team();
    const bobs = await listen(bob, drive);
    const alices = await listen(alice, drive);
    await until(bobs, 2);
    await until(alices, 2);

    await removeInClerk(workspaceId, bob);

    expect(await bobs.closed).toBe(4001);
    expect(bobs.messages.slice(2)).toEqual([{ type: "removed" }]);
    await until(alices, 3);
    expect(alices.messages[2]).toEqual({
      type: "generation",
      generation: 1,
      needsGeneration: true,
    });
  });

  it("marks the Workspace and its Drives as needing a new generation, to be sealed to the Members left", async () => {
    const { alice, bob, carol, workspaceId, drive } = await team3();

    await removeInClerk(workspaceId, bob);

    const workspace = await workspaceOf(alice, workspaceId);
    expect(workspace).toMatchObject({ generation: 1, needsGeneration: true, previousKeys: [] });
    expect(workspace?.members?.map((m) => m.userId).sort()).toEqual(
      [alice.userId, carol.userId].sort(),
    );
    const read = (await (await call("GET", `/v1/drives/${drive}`, alice)).json()) as unknown;
    expect(read).toMatchObject({ generation: 1, workspaceGeneration: 1, needsGeneration: true });
  });

  it("needs no new generation for a Member no Workspace Key was ever sealed to", async () => {
    const { alice, workspaceId } = await team();
    const dave = await newAccount(clerk, "removal");
    clerk.organizations.find((o) => o.id === workspaceId)?.members.set(dave.userId, "org:member");

    await removeInClerk(workspaceId, dave);

    expect(await workspaceOf(alice, workspaceId)).toMatchObject({ needsGeneration: false });
  });
});

describe("a Member who joins around a removal", () => {
  it("waits while the Workspace needs a new Workspace Key, and is sealed to at the new one", async () => {
    const { alice, bob, workspaceId } = await team();
    const dave = await newAccount(clerk, "removal");
    await removeInClerk(workspaceId, bob);
    await invite(alice, workspaceId, dave.email);
    await accept(dave, workspaceId);

    expect(await workspaceOf(alice, workspaceId)).toMatchObject({ newMembers: [] });
    const early = await sealTo(alice, workspaceId, dave, 1);
    expect(early.status).toBe(409);
    expect(await early.json()).toMatchObject({ error: "old_generation" });

    const made = await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...alice,
      body: nextWorkspaceKey(2, [alice]),
    });
    expect(made.status).toBe(200);
    expect(await workspaceOf(alice, workspaceId)).toMatchObject({
      generation: 2,
      newMembers: [{ userId: dave.userId }],
    });
    expect((await sealTo(alice, workspaceId, dave, 2)).status).toBe(204);
    expect(await workspaceOf(dave, workspaceId)).toMatchObject({
      generation: 2,
      sealedKey: sealedWorkspaceKey(2),
    });
  });

  it("is no longer waiting once removed before any key was sealed to them", async () => {
    const { alice, workspaceId } = await team();
    const dave = await newAccount(clerk, "removal");
    await invite(alice, workspaceId, dave.email);
    await accept(dave, workspaceId);

    await removeInClerk(workspaceId, dave);

    expect(await workspaceOf(alice, workspaceId)).toMatchObject({
      needsGeneration: false,
      newMembers: [],
    });
  });
});

describe("POST /v1/workspaces/:workspaceId/generations", () => {
  it("keeps the new Workspace Key, sealed to each Member left, holding the one before", async () => {
    const { alice, bob, carol, workspaceId } = await team3();
    await removeInClerk(workspaceId, bob);

    const made = await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...carol,
      body: nextWorkspaceKey(2, [alice, carol]),
    });

    expect(made.status).toBe(200);
    expect(await made.json()).toMatchObject({
      generation: 2,
      needsGeneration: false,
      sealedKey: sealedWorkspaceKey(11),
      previousKeys: [previousWorkspaceKey(2)],
    });
    expect(await workspaceOf(alice, workspaceId)).toMatchObject({
      generation: 2,
      sealedKey: sealedWorkspaceKey(10),
    });
    expect((await workspaceOf(alice, workspaceId))?.members).toBeUndefined();
  });

  it("keeps only the first of two made at once", async () => {
    const { alice, bob, carol, workspaceId } = await team3();
    await removeInClerk(workspaceId, bob);
    await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...carol,
      body: nextWorkspaceKey(2, [alice, carol]),
    });

    const second = await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...alice,
      body: { ...nextWorkspaceKey(2, [alice, carol]), previousKey: previousWorkspaceKey(9) },
    });

    expect(second.status).toBe(409);
    expect(await second.json()).toMatchObject({ error: "old_generation" });
    expect(await workspaceOf(alice, workspaceId)).toMatchObject({
      previousKeys: [previousWorkspaceKey(2)],
    });
  });

  it("refuses one sealed to the removed Member, or missing a Member", async () => {
    const { alice, bob, carol, workspaceId } = await team3();
    await removeInClerk(workspaceId, bob);

    for (const members of [[alice, bob, carol], [alice]]) {
      const made = await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
        ...alice,
        body: nextWorkspaceKey(2, members),
      });
      expect(made.status).toBe(409);
      expect(await made.json()).toMatchObject({ error: "members_changed" });
    }
    expect(await workspaceOf(alice, workspaceId)).toMatchObject({ generation: 1 });
  });

  it("is sealed only to the Members Clerk still counts, though a webhook was missed", async () => {
    const { alice, bob, carol, workspaceId } = await team3();
    // Carol leaves in Clerk, and her webhook never arrives. What Clerk said about her when
    // she joined runs out.
    clerk.removeMember(workspaceId, carol.userId);
    vi.useFakeTimers({ toFake: ["Date"], now: Date.now() + 5 * 60 * 1000 + 1 });
    await removeInClerk(workspaceId, bob);

    const workspace = await workspaceOf(alice, workspaceId);
    expect(workspace?.members?.map((m) => m.userId)).toEqual([alice.userId]);
    const toCarol = await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...alice,
      body: nextWorkspaceKey(2, [alice, carol]),
    });
    expect(toCarol.status).toBe(409);
    expect(await toCarol.json()).toMatchObject({ error: "members_changed" });

    const made = await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...alice,
      body: nextWorkspaceKey(2, [alice]),
    });

    expect(made.status).toBe(200);
  });

  it("refuses the removed Member, as if the Workspace didn't exist", async () => {
    const { alice, bob, carol, workspaceId } = await team3();
    await removeInClerk(workspaceId, bob);

    const made = await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...bob,
      body: nextWorkspaceKey(2, [alice, carol]),
    });

    expect(made.status).toBe(404);
    expect(await made.json()).toMatchObject({ error: "workspace_not_found" });
  });
});

describe("a Drive's next generation after a removal", () => {
  /** The next Drive Key Generation of a Drive at generation 1, wrapped under `workspaceGeneration`. */
  function nextDriveKey(workspaceGeneration?: number) {
    return {
      generation: 2,
      ...(workspaceGeneration === undefined ? {} : { workspaceGeneration }),
      wrappedKey: wrappedKey(2),
      previousKey: `0x${"22".repeat(72)}`,
      agents: [],
    };
  }

  it("is refused under the old Workspace Key, and kept under the new one", async () => {
    const { alice, bob, workspaceId, drive } = await team();
    await removeInClerk(workspaceId, bob);

    for (const workspaceGeneration of [undefined, 1]) {
      const early = await call("POST", `/v1/drives/${drive}/generations`, {
        ...alice,
        body: nextDriveKey(workspaceGeneration),
      });
      expect(early.status).toBe(409);
      expect(await early.json()).toMatchObject({ error: "old_generation" });
    }
    await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...alice,
      body: nextWorkspaceKey(2, [alice]),
    });
    const old = await call("POST", `/v1/drives/${drive}/generations`, {
      ...alice,
      body: nextDriveKey(1),
    });
    expect(old.status).toBe(409);

    const made = await call("POST", `/v1/drives/${drive}/generations`, {
      ...alice,
      body: nextDriveKey(2),
    });

    expect(made.status).toBe(200);
    expect(await made.json()).toMatchObject({
      generation: 2,
      workspaceGeneration: 2,
      needsGeneration: false,
    });
  });

  it("is needed by a Drive made while the Workspace waits for its new Workspace Key", async () => {
    const { alice, bob, workspaceId } = await team();
    await removeInClerk(workspaceId, bob);

    const drive = await newDrive(alice, workspaceId);

    const read = (await (await call("GET", `/v1/drives/${drive}`, alice)).json()) as unknown;
    expect(read).toMatchObject({ generation: 1, workspaceGeneration: 1, needsGeneration: true });
  });

  it("lets a Drive made under the new Workspace Key start at the first Drive Key Generation", async () => {
    const { alice, bob, workspaceId } = await team();
    await removeInClerk(workspaceId, bob);
    await call("POST", `/v1/workspaces/${workspaceId}/generations`, {
      ...alice,
      body: nextWorkspaceKey(2, [alice]),
    });

    const drive = await newDrive(alice, workspaceId, 2);

    const read = (await (await call("GET", `/v1/drives/${drive}`, alice)).json()) as unknown;
    expect(read).toMatchObject({ generation: 1, workspaceGeneration: 2, needsGeneration: false });
  });
});
