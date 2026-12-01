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

export type CreatedAgent = { agent: AgentSummary; apiKey: string };

/**
 * Accepts the key only if Clerk verifies it and it is the key made for the Agent its claim names.
 * Clerk's answer is cached for `AGENT_KEY_CACHE_MS`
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

export async function listAgents(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<AgentSummary[]> {
  await requireAdmin(env, userId, workspaceId);
  const agents = await env.WORKSPACE_STATE.getByName(workspaceId).agents();
  return agents.map(summary);
}

/** Nothing is left behind when it throws */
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
    await takeApart(env, agent);
    await revokeAgentKey(env, agent.apiKeyId).catch((revokeError: unknown) => {
      console.error("revoking the API key of an Agent that failed to be made failed", revokeError);
    });
    throw error;
  }
  return { agent: summary(agent), apiKey: key.secret };
}

/**
 * Revokes the key first, so a Clerk failure changes nothing. Each of the Agent's Drives then
 * needs a new Drive Key Generation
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
  await revokeAgentKey(env, agent.apiKeyId);
  const remaining = agents
    .filter((a) => a.agentId !== agentId)
    .map(({ agentId: id, publicKey }) => ({ agentId: id, publicKey }));
  await takeApart(env, agent, remaining);
}

async function takeApart(
  env: CloudflareBindings,
  agent: AgentRecord,
  remaining?: { agentId: Hex; publicKey: Hex }[],
): Promise<void> {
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

function summary({ apiKeyId: _id, keyHash: _hash, ...agent }: AgentRecord): AgentSummary {
  return agent;
}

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
