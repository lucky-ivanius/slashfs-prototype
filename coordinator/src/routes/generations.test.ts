import { exports } from "cloudflare:workers";
import type { Hex } from "viem";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { FakeClerk } from "../test/clerk.ts";
import {
  call,
  createDrive,
  driveId,
  head,
  personalWorkspace,
  publicKey,
  wrappedKey,
} from "../test/drives.ts";
import { bearer, withClerkJwks } from "../test/sign-in.ts";

// One fake for the whole file: Clerk's client keeps the first `fetch` it is given.
const clerk = new FakeClerk();

beforeEach(() => {
  clerk.reset();
  vi.stubGlobal(
    "fetch",
    withClerkJwks(
      clerk.wrap((input) =>
        Promise.reject(new Error(`generations call nothing but Clerk: ${new Request(input).url}`)),
      ),
    ),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

type Admin = { userId: string; authorization: string };

let users = 0;
/** A Clerk user no other test has used, with their personal Workspace set up. */
async function newAdmin(): Promise<Admin> {
  users += 1;
  const userId = `user_generations${users}`;
  const authorization = await bearer(userId);
  await personalWorkspace(authorization);
  return { userId, authorization };
}

let drives = 0;
/** A Drive in the Admin's personal Workspace that no other test uses. */
async function newDrive(admin: Admin): Promise<Hex> {
  drives += 1;
  const id = driveId(0x6e40 + drives);
  await createDrive(admin.authorization, id);
  return id;
}

/** Stand-in bytes for a Drive Key sealed to an Agent. The Coordinator can't open it. */
function sealedKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(96)}`;
}

/** Stand-in bytes for a previous Drive Key encrypted under the next one. */
function previousKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(72)}`;
}

type Agent = { agentId: Hex; authorization: string; publicKey: Hex };

let agents = 0;
/** Makes a read-write Agent of the Admin's Workspace for `ids`, at generation 1. */
async function makeAgent(admin: Admin, ids: Hex[]): Promise<Agent> {
  agents += 1;
  const key = publicKey(0x40 + agents);
  const response = await call("POST", `/v1/workspaces/${admin.userId}/agents`, {
    authorization: admin.authorization,
    body: {
      name: `Agent ${agents}`,
      publicKey: key,
      drives: ids.map((id) => ({
        driveId: id,
        access: "read_write",
        generation: 1,
        sealedKey: sealedKey(1),
      })),
    },
  });
  const made = (await response.json()) as { agent: { agentId: Hex }; apiKey: string };
  if (response.status !== 201) {
    throw new Error(`making the Agent failed: ${response.status} ${JSON.stringify(made)}`);
  }
  return { agentId: made.agent.agentId, authorization: `Bearer ${made.apiKey}`, publicKey: key };
}

async function removeAgent(admin: Admin, agent: Agent): Promise<void> {
  const response = await call(
    "DELETE",
    `/v1/workspaces/${admin.userId}/agents/${agent.agentId}`,
    admin,
  );
  if (response.status !== 204) {
    throw new Error(`removing the Agent failed: ${response.status} ${await response.text()}`);
  }
}

type Drive = {
  generation: number;
  wrappedKey: Hex;
  previousKeys: Hex[];
  needsGeneration: boolean;
  agents: { agentId: Hex; publicKey: Hex }[];
  head: unknown;
};

async function getDrive(caller: { authorization: string }, id: Hex): Promise<Drive> {
  return (await call("GET", `/v1/drives/${id}`, caller)).json();
}

/** A new generation of Drive `id` sealed to `to`, as a Member's app makes it. */
function generation(n: number, to: Agent[], key = wrappedKey(n)) {
  return {
    generation: n,
    wrappedKey: key,
    previousKey: previousKey(n),
    agents: to.map((agent) => ({ agentId: agent.agentId, sealedKey: sealedKey(n) })),
  };
}

function addGeneration(
  caller: { authorization: string },
  id: Hex,
  body: unknown,
): Promise<Response> {
  return call("POST", `/v1/drives/${id}/generations`, {
    authorization: caller.authorization,
    body,
  });
}

function moveHead(caller: { authorization: string }, id: Hex, body: unknown): Promise<Response> {
  return call("PUT", `/v1/drives/${id}/head`, { authorization: caller.authorization, body });
}

/** Opens a Live Sync socket on Drive `id` and returns the messages it hears, as they come. */
async function listen(caller: { authorization: string }, id: Hex): Promise<unknown[]> {
  const response = await exports.default.fetch(`https://coordinator.test/v1/drives/${id}/live`, {
    headers: { authorization: caller.authorization, upgrade: "websocket" },
  });
  const ws = response.webSocket;
  if (response.status !== 101 || ws === null) {
    throw new Error(`Live Sync was refused: ${response.status}`);
  }
  ws.accept();
  const heard: unknown[] = [];
  ws.addEventListener("message", (event) => heard.push(JSON.parse(event.data as string)));
  return heard;
}

/** Waits until `heard` has `count` messages, failing the test after a second. */
async function heardAtLeast(heard: unknown[], count: number): Promise<void> {
  await vi.waitFor(
    () => {
      if (heard.length < count) {
        throw new Error(`heard ${heard.length} of ${count}: ${JSON.stringify(heard)}`);
      }
    },
    { timeout: 1000 },
  );
}

describe("removing an Agent", () => {
  it("marks each of its Drives as needing a new generation, sealed to the Agents left", async () => {
    const admin = await newAdmin();
    const shared = await newDrive(admin);
    const untouched = await newDrive(admin);
    const leaving = await makeAgent(admin, [shared]);
    const staying = await makeAgent(admin, [shared, untouched]);
    const heard = await listen(admin, shared);
    await heardAtLeast(heard, 2);

    await removeAgent(admin, leaving);

    expect(await getDrive(admin, shared)).toMatchObject({
      generation: 1,
      needsGeneration: true,
      agents: [{ agentId: staying.agentId, publicKey: staying.publicKey }],
    });
    expect(await getDrive(admin, untouched)).toMatchObject({
      needsGeneration: false,
      agents: [],
    });
    await heardAtLeast(heard, 3);
    expect(heard[2]).toEqual({ type: "generation", generation: 1, needsGeneration: true });
  });
});

describe("POST /v1/drives/:driveId/generations", () => {
  it("stores the new generation, reseals the Agents left and tells every mount", async () => {
    const admin = await newAdmin();
    const id = await newDrive(admin);
    const leaving = await makeAgent(admin, [id]);
    const staying = await makeAgent(admin, [id]);
    await removeAgent(admin, leaving);
    const heard = await listen(staying, id);
    await heardAtLeast(heard, 2);

    const response = await addGeneration(admin, id, generation(2, [staying]));

    expect(response.status).toBe(200);
    const drive = {
      generation: 2,
      wrappedKey: wrappedKey(2),
      previousKeys: [previousKey(2)],
      needsGeneration: false,
      agents: [],
    };
    expect(await response.json()).toMatchObject(drive);
    expect(await getDrive(admin, id)).toMatchObject(drive);
    expect(await getDrive(staying, id)).toMatchObject({
      generation: 2,
      sealedKey: sealedKey(2),
      previousKeys: [previousKey(2)],
    });
    await heardAtLeast(heard, 3);
    expect(heard[2]).toEqual({ type: "generation", generation: 2, needsGeneration: false });
  });

  it("keeps exactly one of two generations made at once, and refuses the other", async () => {
    const admin = await newAdmin();
    const id = await newDrive(admin);
    await removeAgent(admin, await makeAgent(admin, [id]));

    const racing = await Promise.all([
      addGeneration(admin, id, generation(2, [], wrappedKey(0x21))),
      addGeneration(admin, id, generation(2, [], wrappedKey(0x22))),
    ]);

    expect(racing.map((r) => r.status).sort((a, b) => a - b)).toEqual([200, 409]);
    const lost = racing.find((r) => r.status === 409) as Response;
    expect(await lost.json()).toMatchObject({ error: "old_generation" });
    const won = (await racing.find((r) => r.status === 200)?.json()) as Drive;
    const drive = await getDrive(admin, id);
    expect(drive.generation).toBe(2);
    expect(drive.wrappedKey).toBe(won.wrappedKey);
    expect(drive.previousKeys).toHaveLength(1);
  });

  it("refuses a generation the Drive isn't waiting for, and changes nothing", async () => {
    const admin = await newAdmin();
    const id = await newDrive(admin);

    const unasked = await addGeneration(admin, id, generation(2, []));
    await removeAgent(admin, await makeAgent(admin, [id]));
    const skipping = await addGeneration(admin, id, generation(3, []));

    for (const response of [unasked, skipping]) {
      expect(response.status).toBe(409);
      expect(await response.json()).toMatchObject({ error: "old_generation" });
    }
    expect(await getDrive(admin, id)).toMatchObject({ generation: 1, needsGeneration: true });
  });

  it("refuses a generation not sealed to exactly the Drive's Agents", async () => {
    const admin = await newAdmin();
    const id = await newDrive(admin);
    const leaving = await makeAgent(admin, [id]);
    const staying = await makeAgent(admin, [id]);
    await removeAgent(admin, leaving);

    for (const to of [[], [staying, leaving]]) {
      const response = await addGeneration(admin, id, generation(2, to));
      expect(response.status).toBe(409);
      expect(await response.json()).toMatchObject({ error: "agents_changed" });
    }
    expect(await getDrive(staying, id)).toMatchObject({ generation: 1, sealedKey: sealedKey(1) });
  });

  it("must also be sealed to an Agent made while the generation was needed", async () => {
    const admin = await newAdmin();
    const id = await newDrive(admin);
    await removeAgent(admin, await makeAgent(admin, [id]));
    const latecomer = await makeAgent(admin, [id]);

    expect(await getDrive(admin, id)).toMatchObject({
      agents: [{ agentId: latecomer.agentId, publicKey: latecomer.publicKey }],
    });
    const without = await addGeneration(admin, id, generation(2, []));
    const with_ = await addGeneration(admin, id, generation(2, [latecomer]));

    expect(without.status).toBe(409);
    expect(await without.json()).toMatchObject({ error: "agents_changed" });
    expect(with_.status).toBe(200);
    expect(await getDrive(latecomer, id)).toMatchObject({ generation: 2, sealedKey: sealedKey(2) });
  });

  it("is for Members only, and answers for another account's Drive as if it didn't exist", async () => {
    const admin = await newAdmin();
    const other = await newAdmin();
    const id = await newDrive(admin);
    const agent = await makeAgent(admin, [id]);
    await removeAgent(admin, await makeAgent(admin, [id]));

    const byAgent = await addGeneration(agent, id, generation(2, [agent]));
    const byOutsider = await addGeneration(other, id, generation(2, [agent]));

    expect(byAgent.status).toBe(403);
    expect(await byAgent.json()).toMatchObject({ error: "not_for_agents" });
    expect(byOutsider.status).toBe(404);
    expect(await getDrive(admin, id)).toMatchObject({ generation: 1 });
  });

  it.each([
    ["generation 1", { generation: 1 }],
    ["no wrappedKey", { wrappedKey: undefined }],
    ["a short previousKey", { previousKey: `0x${"ab".repeat(71)}` }],
    ["no agents", { agents: undefined }],
    [
      "an Agent twice",
      { agents: [1, 1].map(() => ({ agentId: `0x${"ab".repeat(16)}`, sealedKey: sealedKey(1) })) },
    ],
    ["a short sealedKey", { agents: [{ agentId: `0x${"ab".repeat(16)}`, sealedKey: "0x01" }] }],
  ])("refuses a body with %s", async (_, change) => {
    const admin = await newAdmin();
    const id = await newDrive(admin);

    const response = await addGeneration(admin, id, { ...generation(2, []), ...change });

    expect(response.status).toBe(400);
  });
});

describe("a Head move after a new generation", () => {
  it("is refused when sealed with the old generation, and moves once sealed again", async () => {
    const admin = await newAdmin();
    const id = await newDrive(admin);
    const agent = await makeAgent(admin, [id]);
    await moveHead(admin, id, { expected: null, head: head(10), generation: 1 });
    await removeAgent(admin, await makeAgent(admin, [id]));
    await addGeneration(admin, id, generation(2, [agent]));

    const old = await moveHead(admin, id, { expected: head(10), head: head(11), generation: 1 });
    const unnamed = await moveHead(agent, id, { expected: head(10), head: head(12) });

    for (const refused of [old, unnamed]) {
      expect(refused.status).toBe(409);
      expect(await refused.json()).toMatchObject({ error: "old_generation" });
    }
    expect((await getDrive(admin, id)).head).toEqual(head(10));
    const resealed = await moveHead(agent, id, {
      expected: head(10),
      head: head(13),
      generation: 2,
    });
    expect(resealed.status).toBe(200);
    expect((await getDrive(admin, id)).head).toEqual(head(13));
  });

  it("is still taken at the old generation until a new one is made", async () => {
    const admin = await newAdmin();
    const id = await newDrive(admin);
    await removeAgent(admin, await makeAgent(admin, [id]));

    const moved = await moveHead(admin, id, { expected: null, head: head(20), generation: 1 });

    expect(moved.status).toBe(200);
  });
});
