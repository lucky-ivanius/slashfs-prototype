/**
 * Agents (SPEC §5.6, ADR-0018): programs an Admin sets up to use some of a Workspace's
 * Drives, each read-only or read-write, with credentials of their own.
 *
 * An Admin's Mac makes the Agent's X25519 key pair and seals each chosen Drive Key to it.
 * {@link createAgent} makes the Agent's Clerk API key, keeps the Agent in its Workspace's
 * {@link WorkspaceState} and gives each Drive's {@link DriveState} its grant. The app puts
 * the API key and the Agent's private key in the Agent token, which it shows once.
 *
 * An Agent calls with its API key as the bearer token. {@link agentCaller} accepts it only
 * if Clerk verified it, it carries the Agent claim, it is the key made for the Agent the
 * claim names, and that Agent is still in its Workspace. Clerk's answer is kept for 5
 * minutes in the key's {@link AgentKey}. {@link removeAgent} revokes the key, forgets that
 * answer and takes the Agent's grants away, so its token stops working at once. It also
 * marks each of the Agent's Drives as needing a new Drive Key Generation, so nothing
 * Committed afterwards opens with the key it had (ADR-0017).
 *
 * An Agent of a Workspace the caller isn't an Admin of answers like one that doesn't exist.
 */

import type { Hex } from "viem";
import { bytesToHex, sha256, stringToBytes } from "viem";

import { AGENT_KEY_CACHE_MS } from "../durable-objects/agent-key.ts";
import type { AgentRecord, AgentSummary } from "../durable-objects/workspace-state.ts";
import { MAX_AGENTS_PER_WORKSPACE } from "../durable-objects/workspace-state.ts";
import type { CreateAgentRequest } from "../lib/agent-request.ts";
import { createAgentKey, revokeAgentKey, verifyKey } from "../lib/clerk.ts";
import { CoordinatorError, agentNotSignedIn } from "../lib/errors.ts";
import type { Caller } from "../types.ts";
import { requireAdmin, workspaceNotFound } from "./membership.ts";

/** A new Agent, and the API key it signs in with, which is shown only now. */
export type CreatedAgent = { agent: AgentSummary; apiKey: string };

/**
 * The Agent whose API key `secret` is, as it calls now.
 *
 * @throws {CoordinatorError} 401 `not_signed_in` if Clerk refuses the key, it isn't an
 *   Agent's, or its Agent was removed; 502 `clerk_failed` if Clerk can't be asked.
 */
export async function agentCaller(env: CloudflareBindings, secret: string): Promise<Caller> {
  const now = Date.now();
  const cache = env.AGENT_KEY.getByName(keyHash(secret));
  let verified = await cache.recall(now);
  if (verified === null) {
    const key = await verifyKey(env, secret);
    if (key === null) {
      throw agentNotSignedIn("the Agent token is not valid, or its Agent was removed");
    }
    // Users can make their own API keys through Clerk's Frontend API, so a key is an
    // Agent's only with the claim the Coordinator puts on it, for the Workspace it names.
    if (key.claim === null || key.subject !== key.claim.workspaceId) {
      throw agentNotSignedIn("this API key was not made for a slashfs Agent");
    }
    verified = { ...key.claim, apiKeyId: key.id };
    await cache.remember(verified, now + AGENT_KEY_CACHE_MS);
  }
  const agent = await env.WORKSPACE_STATE.getByName(verified.workspaceId).connectAgent(
    verified.agentId as Hex,
    now,
  );
  // The claim alone could be copied onto a user's own key: only the key made for the Agent
  // signs it in.
  if (agent === null || agent.apiKeyId !== verified.apiKeyId) {
    throw agentNotSignedIn("the Agent token is not valid, or its Agent was removed");
  }
  return {
    kind: "agent",
    workspaceId: agent.workspaceId,
    agentId: agent.agentId,
    drives: agent.drives,
  };
}

/**
 * The Agents of `workspaceId`, for its Admin `userId`.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` if `userId` is not its Member; 403
 *   `not_admin` if they are a Member but not an Admin.
 */
export async function listAgents(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<AgentSummary[]> {
  await requireAdmin(env, userId, workspaceId);
  const agents = await env.WORKSPACE_STATE.getByName(workspaceId).agents();
  return agents.map(summary);
}

/**
 * Makes an Agent of `workspaceId`, for its Admin `userId`, with its Clerk API key and a
 * grant on each Drive it is made for.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` if `userId` is not its Member or it
 *   isn't set up; 403 `not_admin` if they are a Member but not an Admin; 404 `drive_not_found` if a Drive isn't the Workspace's; 409
 *   `old_generation` if a key was sealed for another generation than its Drive's; 403
 *   `too_many_agents` if the Workspace is full; 502 `clerk_failed` if Clerk fails. Nothing is
 *   left behind when it throws.
 */
export async function createAgent(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  request: CreateAgentRequest,
): Promise<CreatedAgent> {
  await requireAdmin(env, userId, workspaceId);
  const workspace = env.WORKSPACE_STATE.getByName(workspaceId);
  if ((await workspace.get()) === null) {
    throw workspaceNotFound(workspaceId);
  }
  if (!(await workspace.hasRoomForAgent())) {
    throw tooManyAgents();
  }
  // Every Drive is checked before Clerk is asked for a key, so a bad request costs nothing.
  const drives = await Promise.all(
    request.drives.map(async (grant) => ({
      grant,
      drive: await env.DRIVE_STATE.getByName(grant.driveId).get([workspaceId]),
    })),
  );
  for (const { grant, drive } of drives) {
    if (drive === null) {
      throw new CoordinatorError(
        404,
        "drive_not_found",
        `the Workspace has no Drive with ID ${grant.driveId}`,
      );
    }
    if (drive.generation !== grant.generation) {
      throw oldGeneration();
    }
  }

  const agentId = randomAgentId();
  const key = await createAgentKey(env, {
    claim: { workspaceId, agentId },
    name: request.name,
    createdBy: userId,
  });
  const agent: AgentRecord = {
    agentId,
    workspaceId,
    name: request.name,
    publicKey: request.publicKey,
    drives: request.drives.map(({ driveId, access }) => ({ driveId, access })),
    createdAt: Date.now(),
    lastConnectedAt: null,
    apiKeyId: key.id,
    keyHash: keyHash(key.secret),
  };
  try {
    const added = await workspace.addAgent(agent);
    switch (added.outcome) {
      case "added":
        break;
      case "not_found":
        throw workspaceNotFound(workspaceId);
      case "full":
        throw tooManyAgents();
      default: {
        const _exhaustive: never = added.outcome;
        return _exhaustive;
      }
    }
    for (const grant of request.drives) {
      const granted = await env.DRIVE_STATE.getByName(grant.driveId).grantAgent(
        workspaceId,
        agentId,
        request.publicKey,
        grant,
      );
      if (granted.outcome === "old_generation") {
        throw oldGeneration();
      }
      if (granted.outcome === "not_found") {
        throw new CoordinatorError(
          404,
          "drive_not_found",
          `the Workspace has no Drive with ID ${grant.driveId}`,
        );
      }
    }
  } catch (error) {
    // Undone in full, so a failed creation leaves no Agent and no working key.
    await takeApart(env, agent);
    await revokeAgentKey(env, agent.apiKeyId).catch((revokeError: unknown) => {
      console.error("revoking the API key of an Agent that failed to be made failed", revokeError);
    });
    throw error;
  }
  return { agent: summary(agent), apiKey: key.secret };
}

/**
 * Removes the Agent `agentId` of `workspaceId`, for its Admin `userId`: revokes its API key,
 * forgets Clerk's answer about it and takes away its grants, so its token stops working at
 * once. Each of its Drives then needs a new Drive Key Generation, which Live Sync tells their
 * mounts.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` if `userId` is not its Member; 403
 *   `not_admin` if they are a Member but not an Admin; 404 `agent_not_found` if it has no such Agent; 502 `clerk_failed` if Clerk can't revoke the
 *   key, and then nothing changed.
 */
export async function removeAgent(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  agentId: Hex,
): Promise<void> {
  await requireAdmin(env, userId, workspaceId);
  const workspace = env.WORKSPACE_STATE.getByName(workspaceId);
  const agents = await workspace.agents();
  const agent = agents.find((a) => a.agentId === agentId);
  if (agent === undefined) {
    throw new CoordinatorError(
      404,
      "agent_not_found",
      `the Workspace has no Agent with ID ${agentId}`,
    );
  }
  // Revoked first: if Clerk fails, the Agent is still listed, and removing it again retries.
  await revokeAgentKey(env, agent.apiKeyId);
  const remaining = agents
    .filter((a) => a.agentId !== agentId)
    .map(({ agentId: id, publicKey }) => ({ agentId: id, publicKey }));
  await takeApart(env, agent, remaining);
}

/**
 * Takes `agent` out of its Workspace, its Drives and the key cache. With `remaining`, the
 * Workspace's other Agents, it was in use, so each of its Drives needs a new Drive Key
 * Generation; without, it never was, as when making it failed.
 */
async function takeApart(
  env: CloudflareBindings,
  agent: AgentRecord,
  remaining?: { agentId: Hex; publicKey: Hex }[],
): Promise<void> {
  // The Drives first and the Workspace last: if a Drive fails, the Agent is still listed,
  // and removing it again marks every Drive that still needs it.
  await Promise.all(
    agent.drives.map(({ driveId }) => {
      const drive = env.DRIVE_STATE.getByName(driveId);
      return remaining === undefined
        ? drive.revokeAgent(agent.agentId)
        : drive.removeAgent(agent.agentId, remaining);
    }),
  );
  await env.AGENT_KEY.getByName(agent.keyHash).forget();
  await env.WORKSPACE_STATE.getByName(agent.workspaceId).removeAgent(agent.agentId);
}

/** What an Admin sees of an Agent: everything but its key's ID and hash. */
function summary({ apiKeyId: _id, keyHash: _hash, ...agent }: AgentRecord): AgentSummary {
  return agent;
}

/** The SHA-256 of an API key's secret, which names its cache entry. */
function keyHash(secret: string): Hex {
  return sha256(stringToBytes(secret));
}

function randomAgentId(): Hex {
  return bytesToHex(crypto.getRandomValues(new Uint8Array(16)));
}

function tooManyAgents(): CoordinatorError {
  return new CoordinatorError(
    403,
    "too_many_agents",
    `the Workspace already has ${MAX_AGENTS_PER_WORKSPACE} Agents, the most one may have`,
  );
}

function oldGeneration(): CoordinatorError {
  return new CoordinatorError(
    409,
    "old_generation",
    "a Drive Key was sealed for another Drive Key Generation than its Drive's; nothing was changed",
  );
}
