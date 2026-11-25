import { env, exports } from "cloudflare:workers";
import { type Hex, sha256, stringToBytes } from "viem";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { FakeClerk } from "../test/clerk.ts";
import { call, createDrive, driveId, head, personalWorkspace, publicKey } from "../test/drives.ts";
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
          new Error(`the Agent routes call nothing but Clerk: ${new Request(input).url}`),
        ),
      ),
    ),
  );
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

let users = 0;
/** A Clerk user no other test has used, with their personal Workspace set up. */
async function newAdmin(): Promise<{ userId: string; authorization: string }> {
  users += 1;
  const userId = `user_agents${users}`;
  const authorization = await bearer(userId);
  await personalWorkspace(authorization);
  return { userId, authorization };
}

let drives = 0;
/** A Drive in the Admin's personal Workspace that no other test uses. */
async function newDrive(authorization: string): Promise<Hex> {
  drives += 1;
  const id = driveId(0xa9e0 + drives);
  await createDrive(authorization, id);
  return id;
}

/** Stand-in bytes for a Drive Key sealed to an Agent with HPKE. The Coordinator can't open it. */
function sealedKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(96)}`;
}

type Access = "read_write" | "read_only";

function agentBody(grants: { driveId: Hex; access: Access }[], name = "CI sandbox") {
  return {
    name,
    publicKey: publicKey(7),
    drives: grants.map((grant, i) => ({ ...grant, generation: 1, sealedKey: sealedKey(i + 1) })),
  };
}

type Made = { agentId: Hex; authorization: string };

/** Makes an Agent of the Admin's personal Workspace, failing the test if it is refused. */
async function makeAgent(
  admin: { userId: string; authorization: string },
  grants: { driveId: Hex; access: Access }[],
): Promise<Made> {
  const response = await call("POST", `/v1/workspaces/${admin.userId}/agents`, {
    authorization: admin.authorization,
    body: agentBody(grants),
  });
  const made = (await response.json()) as { agent: { agentId: Hex }; apiKey: string };
  if (response.status !== 201) {
    throw new Error(`making the Agent failed: ${response.status} ${JSON.stringify(made)}`);
  }
  return { agentId: made.agent.agentId, authorization: `Bearer ${made.apiKey}` };
}

async function json(response: Response | Promise<Response>): Promise<unknown> {
  return (await response).json();
}

describe("making an Agent", () => {
  it("makes a Clerk API key with the Agent claim, shown once, and lists the Agent", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);

    const response = await call("POST", `/v1/workspaces/${admin.userId}/agents`, {
      authorization: admin.authorization,
      body: agentBody([{ driveId: drive, access: "read_write" }]),
    });

    expect(response.status).toBe(201);
    const made = (await response.json()) as { agent: Record<string, unknown>; apiKey: string };
    const agentId = made.agent.agentId as string;
    expect(agentId).toMatch(/^0x[0-9a-f]{32}$/);
    const [key] = clerk.keys;
    expect(made.apiKey).toBe(key?.secret);
    expect(key).toMatchObject({
      name: "CI sandbox",
      subject: admin.userId,
      claims: { slashfs_agent_id: agentId, slashfs_workspace_id: admin.userId },
      createdBy: admin.userId,
      revoked: false,
    });
    const agent = {
      agentId,
      workspaceId: admin.userId,
      name: "CI sandbox",
      publicKey: publicKey(7),
      drives: [{ driveId: drive, access: "read_write" }],
      createdAt: expect.any(Number),
      lastConnectedAt: null,
    };
    expect(made.agent).toEqual(agent);
    expect(await json(call("GET", `/v1/workspaces/${admin.userId}/agents`, admin))).toEqual({
      agents: [agent],
    });
  });

  it("refuses a Drive outside the Workspace, and makes no key", async () => {
    const admin = await newAdmin();
    const other = await newAdmin();
    const theirs = await newDrive(other.authorization);

    const response = await call("POST", `/v1/workspaces/${admin.userId}/agents`, {
      authorization: admin.authorization,
      body: agentBody([{ driveId: theirs, access: "read_only" }]),
    });

    expect(response.status).toBe(404);
    expect(await response.json()).toMatchObject({ error: "drive_not_found" });
    expect(clerk.keys).toEqual([]);
  });

  it("refuses a key sealed for another Drive Key Generation, and makes no key", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const body = agentBody([{ driveId: drive, access: "read_only" }]);

    const response = await call("POST", `/v1/workspaces/${admin.userId}/agents`, {
      authorization: admin.authorization,
      body: { ...body, drives: body.drives.map((d) => ({ ...d, generation: 2 })) },
    });

    expect(response.status).toBe(409);
    expect(await response.json()).toMatchObject({ error: "old_generation" });
    expect(clerk.keys).toEqual([]);
  });

  it("is for the Workspace's Admin only", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const stranger = await newAdmin();
    const path = `/v1/workspaces/${admin.userId}/agents`;

    const made = await call("POST", path, {
      authorization: stranger.authorization,
      body: agentBody([{ driveId: drive, access: "read_only" }]),
    });
    const listed = await call("GET", path, stranger);

    expect(made.status).toBe(404);
    expect(await made.json()).toMatchObject({ error: "workspace_not_found" });
    expect(listed.status).toBe(404);
    expect(clerk.keys).toEqual([]);
  });

  it("refuses a body that names a Drive twice, or none", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const path = `/v1/workspaces/${admin.userId}/agents`;
    const grant = { driveId: drive, access: "read_only" as const };

    for (const body of [agentBody([grant, grant]), agentBody([]), agentBody([grant], " x ")]) {
      const response = await call("POST", path, { authorization: admin.authorization, body });
      expect(response.status).toBe(400);
    }
    expect(clerk.keys).toEqual([]);
  });

  it("says so when Clerk fails, and keeps no Agent", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    clerk.failWith = 503;

    const response = await call("POST", `/v1/workspaces/${admin.userId}/agents`, {
      authorization: admin.authorization,
      body: agentBody([{ driveId: drive, access: "read_only" }]),
    });

    expect(response.status).toBe(502);
    expect(await response.json()).toMatchObject({ error: "clerk_failed" });
    clerk.failWith = null;
    expect(await json(call("GET", `/v1/workspaces/${admin.userId}/agents`, admin))).toEqual({
      agents: [],
    });
  });
});

describe("an Agent's token", () => {
  it("reaches only the Drives it was made for, with their sealed keys and access", async () => {
    const admin = await newAdmin();
    const writable = await newDrive(admin.authorization);
    const readable = await newDrive(admin.authorization);
    const hidden = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [
      { driveId: writable, access: "read_write" },
      { driveId: readable, access: "read_only" },
    ]);

    const listed = await json(call("GET", "/v1/drives", agent));
    const other = await call("GET", `/v1/drives/${hidden}`, agent);

    expect(listed).toEqual({
      agentId: agent.agentId,
      drives: [
        {
          workspaceId: admin.userId,
          driveId: writable,
          access: "read_write",
          generation: 1,
          sealedKey: sealedKey(1),
          previousKeys: [],
          head: null,
        },
        {
          workspaceId: admin.userId,
          driveId: readable,
          access: "read_only",
          generation: 1,
          sealedKey: sealedKey(2),
          previousKeys: [],
          head: null,
        },
      ],
    });
    expect(other.status).toBe(404);
    expect(await other.json()).toMatchObject({ error: "drive_not_found" });
    const moved = await call("PUT", `/v1/drives/${hidden}/head`, {
      ...agent,
      body: { expected: null, head: head(1) },
    });
    expect(moved.status).toBe(404);
  });

  it("records when the Agent last connected", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_only" }]);
    const before = Date.now();

    await call("GET", "/v1/drives", agent);

    const { agents } = (await json(
      call("GET", `/v1/workspaces/${admin.userId}/agents`, admin),
    )) as {
      agents: { lastConnectedAt: number }[];
    };
    expect(agents[0]?.lastConnectedAt).toBeGreaterThanOrEqual(before);
  });

  it("moves the Head for a read-write Agent, alongside the Admin", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_write" }]);

    const byAgent = await call("PUT", `/v1/drives/${drive}/head`, {
      ...agent,
      body: { expected: null, head: head(1) },
    });
    const byAdmin = await call("PUT", `/v1/drives/${drive}/head`, {
      authorization: admin.authorization,
      body: { expected: head(1), head: head(2) },
    });

    expect(byAgent.status).toBe(200);
    expect(byAdmin.status).toBe(200);
    expect(await json(call("GET", `/v1/drives/${drive}`, agent))).toMatchObject({
      head: head(2),
    });
  });

  it("is refused a Head move or a Commit when the Agent is read-only", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_only" }]);

    const moved = await call("PUT", `/v1/drives/${drive}/head`, {
      ...agent,
      body: { expected: null, head: head(1) },
    });
    const committed = await call("POST", "/v1/commits", {
      ...agent,
      body: { driveId: drive, packs: [{ length: 1, nodes: [{ root: drive, height: 10 }] }] },
    });

    expect(moved.status).toBe(403);
    expect(await moved.json()).toMatchObject({ error: "read_only" });
    expect(committed.status).toBe(403);
    expect(await committed.json()).toMatchObject({ error: "read_only" });
    expect(await json(call("GET", `/v1/drives/${drive}`, agent))).toMatchObject({ head: null });
  });

  it("can't make Drives, manage Agents or read the account", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_write" }]);

    const calls = [
      call("POST", "/v1/drives", {
        ...agent,
        body: { workspaceId: admin.userId, driveId: driveId(0xa9ff), generation: 1 },
      }),
      call("GET", `/v1/workspaces/${admin.userId}/agents`, agent),
      call("DELETE", `/v1/workspaces/${admin.userId}/agents/${agent.agentId}`, agent),
      call("GET", "/v1/workspaces", agent),
      call("GET", "/v1/account", agent),
    ];

    for (const response of await Promise.all(calls)) {
      expect(response.status).toBe(403);
      expect(await response.json()).toMatchObject({ error: "not_for_agents" });
    }
  });

  it("asks Clerk about the key at most once in 5 minutes", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_only" }]);

    await call("GET", "/v1/drives", agent);
    await call("GET", `/v1/drives/${drive}`, agent);
    expect(clerk.verifications).toBe(1);

    vi.useFakeTimers({ toFake: ["Date"], now: Date.now() + 5 * 60 * 1000 + 1 });
    await call("GET", "/v1/drives", agent);
    expect(clerk.verifications).toBe(2);
  });
});

describe("refused API keys", () => {
  it("refuses a Clerk API key made without the Agent claim", async () => {
    const admin = await newAdmin();
    await newDrive(admin.authorization);
    const secret = clerk.userMadeKey(admin.userId);

    const response = await call("GET", "/v1/drives", { authorization: `Bearer ${secret}` });

    expect(response.status).toBe(401);
    expect(await response.json()).toMatchObject({ error: "not_signed_in" });
  });

  it("refuses a user's own key that copies a real Agent's claim", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_write" }]);
    const secret = clerk.userMadeKey(admin.userId, {
      slashfs_agent_id: agent.agentId,
      slashfs_workspace_id: admin.userId,
    });

    const response = await call("GET", "/v1/drives", { authorization: `Bearer ${secret}` });

    expect(response.status).toBe(401);
  });

  it("refuses a key Clerk doesn't know", async () => {
    const response = await call("GET", "/v1/drives", { authorization: "Bearer ak_made_up" });

    expect(response.status).toBe(401);
    expect(await response.json()).toMatchObject({ error: "not_signed_in" });
  });
});

describe("removing an Agent", () => {
  it("revokes its key, and its token is refused on its next call", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_write" }]);
    // Verified, so Clerk's answer is cached.
    expect((await call("GET", "/v1/drives", agent)).status).toBe(200);
    const secret = agent.authorization.slice("Bearer ".length);
    const cached = env.AGENT_KEY.getByName(sha256(stringToBytes(secret)));
    expect(await cached.recall(Date.now())).not.toBeNull();

    const removed = await call(
      "DELETE",
      `/v1/workspaces/${admin.userId}/agents/${agent.agentId}`,
      admin,
    );

    expect(removed.status).toBe(204);
    expect(clerk.keys[0]?.revoked).toBe(true);
    expect(await cached.recall(Date.now())).toBeNull();
    const refused = await call("GET", "/v1/drives", agent);
    expect(refused.status).toBe(401);
    expect(await refused.json()).toMatchObject({ error: "not_signed_in" });
    expect(await json(call("GET", `/v1/workspaces/${admin.userId}/agents`, admin))).toEqual({
      agents: [],
    });
  });

  it("closes the Agent's Live Sync sockets", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_only" }]);
    const response = await exports.default.fetch(
      `https://coordinator.test/v1/drives/${drive}/live`,
      {
        headers: { authorization: agent.authorization, upgrade: "websocket" },
      },
    );
    const ws = response.webSocket;
    if (response.status !== 101 || ws === null) {
      throw new Error(`Live Sync was refused: ${response.status}`);
    }
    const closed = new Promise<number>((resolve) => {
      ws.addEventListener("close", (event) => resolve(event.code));
    });
    ws.accept();

    await call("DELETE", `/v1/workspaces/${admin.userId}/agents/${agent.agentId}`, admin);

    expect(await closed).toBe(4001);
  });

  it("changes nothing when Clerk can't revoke the key", async () => {
    const admin = await newAdmin();
    const drive = await newDrive(admin.authorization);
    const agent = await makeAgent(admin, [{ driveId: drive, access: "read_write" }]);
    clerk.failWith = 503;

    const removed = await call(
      "DELETE",
      `/v1/workspaces/${admin.userId}/agents/${agent.agentId}`,
      admin,
    );

    expect(removed.status).toBe(502);
    clerk.failWith = null;
    expect((await call("GET", "/v1/drives", agent)).status).toBe(200);
  });

  it("is refused for an Agent the Workspace doesn't have", async () => {
    const admin = await newAdmin();
    const other = await newAdmin();
    const drive = await newDrive(other.authorization);
    const theirs = await makeAgent(other, [{ driveId: drive, access: "read_write" }]);

    const response = await call(
      "DELETE",
      `/v1/workspaces/${admin.userId}/agents/${theirs.agentId}`,
      admin,
    );

    expect(response.status).toBe(404);
    expect(await response.json()).toMatchObject({ error: "agent_not_found" });
    expect((await call("GET", "/v1/drives", theirs)).status).toBe(200);
  });
});
