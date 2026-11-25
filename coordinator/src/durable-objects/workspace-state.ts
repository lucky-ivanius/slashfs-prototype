/**
 * One Workspace's state (SPEC §4.2, ADR-0016): its Workspace Key, as the Coordinator can't
 * open it, its Drive Key Generation, and the IDs of its Drives. One instance per Workspace
 * ID. A personal Workspace's ID is its account's Clerk user ID, and its Workspace Key is
 * wrapped under that account's Master Key.
 *
 * Each Drive's own state lives in its {@link DriveState}, which records the Workspace it
 * belongs to and is the one to ask. The list here only says where to look: an ID can outlive
 * a Drive creation that failed half-way, so readers check each Drive and skip the ones that
 * aren't this Workspace's.
 *
 * It also keeps the Workspace's Agents (ADR-0018): each one's name, public key, Drives and
 * their access, the Clerk API key it signs in with, and when it last connected. Each Drive's
 * {@link DriveState} keeps the Drive Key sealed to each of its Agents.
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

import type { AgentAccess } from "../lib/agent-request.ts";

/** The most Drives one Workspace may have, which bounds the work of listing them. */
export const MAX_DRIVES_PER_WORKSPACE = 100;

/** The most Agents one Workspace may have, which bounds the work of listing them. */
export const MAX_AGENTS_PER_WORKSPACE = 100;

/**
 * How stale an Agent's last connection may get before a call records it again, so that an
 * Agent's every call doesn't write.
 */
export const LAST_CONNECTED_GRANULARITY_MS = 60 * 1000;

/** The Drive Key Generation a new Workspace starts at. */
export const FIRST_GENERATION = 1;

/** A Workspace as its Members see it. */
export type WorkspaceRecord = {
  workspaceId: string;
  personal: boolean;
  /** The current Drive Key Generation, from 1. */
  generation: number;
  /** The Workspace Key, wrapped under the account's Master Key. */
  wrappedKey: Hex;
};

/**
 * - `created`: the Workspace is new, at the first generation.
 * - `exists`: it was set up already with this key, so a retry changes nothing.
 * - `taken`: it was set up already with another key, which it keeps.
 */
export type CreateWorkspaceResult =
  | { outcome: "created" | "exists"; workspace: WorkspaceRecord }
  | { outcome: "taken" };

/**
 * - `added`: the Drive is listed in the Workspace.
 * - `not_found`: the Workspace isn't set up yet.
 * - `old_generation`: the Drive Key was wrapped for another generation than the
 *   Workspace's, so its Members couldn't open it. Nothing changed.
 * - `full`: the Workspace has {@link MAX_DRIVES_PER_WORKSPACE} other Drives.
 */
export type AddDriveResult = { outcome: "added" | "not_found" | "old_generation" | "full" };

/** One Drive an Agent uses, and what it may do with it. */
export type AgentDrive = { driveId: Hex; access: AgentAccess };

/** An Agent as the Workspace's Admins see it. */
export type AgentSummary = {
  agentId: Hex;
  workspaceId: string;
  name: string;
  /** The X25519 public key its Drive Keys are sealed to. */
  publicKey: Hex;
  drives: AgentDrive[];
  /** When it was made, in milliseconds since the Unix epoch. */
  createdAt: number;
  /** When it last called the Coordinator, to the minute, or null if it never has. */
  lastConnectedAt: number | null;
};

/** An Agent as the Coordinator keeps it. */
export type AgentRecord = AgentSummary & {
  /** Clerk's ID for the API key the Agent signs in with. */
  apiKeyId: string;
  /** The SHA-256 of the key's secret, which names its {@link AgentKey} cache entry. */
  keyHash: Hex;
};

/**
 * - `added`: the Agent is in the Workspace.
 * - `not_found`: the Workspace isn't set up yet.
 * - `full`: the Workspace has {@link MAX_AGENTS_PER_WORKSPACE} Agents.
 */
export type AddAgentResult = { outcome: "added" | "not_found" | "full" };

const KEY = "workspace";
const DRIVE_PREFIX = "drive:";
const AGENT_PREFIX = "agent:";

export class WorkspaceState extends DurableObject<CloudflareBindings> {
  /** Sets up the personal Workspace of `userId`, whose ID this instance is named by. */
  createPersonal(userId: string, wrappedKey: Hex): CreateWorkspaceResult {
    const stored = this.get();
    if (stored === null) {
      const workspace: WorkspaceRecord = {
        workspaceId: userId,
        personal: true,
        generation: FIRST_GENERATION,
        wrappedKey,
      };
      this.ctx.storage.kv.put<WorkspaceRecord>(KEY, workspace);
      return { outcome: "created", workspace };
    }
    return stored.wrappedKey === wrappedKey
      ? { outcome: "exists", workspace: stored }
      : { outcome: "taken" };
  }

  /** The Workspace, or null before it is set up. */
  get(): WorkspaceRecord | null {
    return this.ctx.storage.kv.get<WorkspaceRecord>(KEY) ?? null;
  }

  /** Lists `driveId` in the Workspace, for a Drive Key wrapped for `generation`. */
  addDrive(driveId: Hex, generation: number): AddDriveResult {
    const workspace = this.get();
    if (workspace === null) {
      return { outcome: "not_found" };
    }
    if (generation !== workspace.generation) {
      return { outcome: "old_generation" };
    }
    const key = DRIVE_PREFIX + driveId;
    if (this.ctx.storage.kv.get(key) !== undefined) {
      return { outcome: "added" };
    }
    if (this.drives().length >= MAX_DRIVES_PER_WORKSPACE) {
      return { outcome: "full" };
    }
    this.ctx.storage.kv.put(key, true);
    return { outcome: "added" };
  }

  removeDrive(driveId: Hex): void {
    this.ctx.storage.kv.delete(DRIVE_PREFIX + driveId);
  }

  /** The IDs of the Workspace's Drives, in Drive ID order. */
  drives(): Hex[] {
    return Array.from(this.ctx.storage.kv.list({ prefix: DRIVE_PREFIX }), ([key]) =>
      key.slice(DRIVE_PREFIX.length),
    ) as Hex[];
  }

  /** Adds `agent` to the Workspace. */
  addAgent(agent: AgentRecord): AddAgentResult {
    if (this.get() === null) {
      return { outcome: "not_found" };
    }
    if (this.#agentKeys().length >= MAX_AGENTS_PER_WORKSPACE) {
      return { outcome: "full" };
    }
    this.ctx.storage.kv.put<AgentRecord>(AGENT_PREFIX + agent.agentId, agent);
    return { outcome: "added" };
  }

  /** Whether the Workspace has room for another Agent. */
  hasRoomForAgent(): boolean {
    return this.#agentKeys().length < MAX_AGENTS_PER_WORKSPACE;
  }

  /** The Workspace's Agents, in Agent ID order. */
  agents(): AgentRecord[] {
    return Array.from(
      this.ctx.storage.kv.list<AgentRecord>({ prefix: AGENT_PREFIX }),
      ([, agent]) => agent,
    );
  }

  /**
   * The Agent `agentId`, if it is in the Workspace, as it calls the Coordinator at `now`. Its
   * last connection is recorded, unless it was recorded less than
   * {@link LAST_CONNECTED_GRANULARITY_MS} ago.
   */
  connectAgent(agentId: Hex, now: number): AgentRecord | null {
    const key = AGENT_PREFIX + agentId;
    const agent = this.ctx.storage.kv.get<AgentRecord>(key);
    if (agent === undefined) {
      return null;
    }
    const last = agent.lastConnectedAt;
    if (last !== null && now - last < LAST_CONNECTED_GRANULARITY_MS) {
      return agent;
    }
    const connected = { ...agent, lastConnectedAt: now };
    this.ctx.storage.kv.put<AgentRecord>(key, connected);
    return connected;
  }

  /** Takes the Agent `agentId` out of the Workspace, and returns it, if it was there. */
  removeAgent(agentId: Hex): AgentRecord | null {
    const key = AGENT_PREFIX + agentId;
    const agent = this.ctx.storage.kv.get<AgentRecord>(key);
    if (agent === undefined) {
      return null;
    }
    this.ctx.storage.kv.delete(key);
    return agent;
  }

  #agentKeys(): string[] {
    return Array.from(this.ctx.storage.kv.list({ prefix: AGENT_PREFIX }), ([key]) => key);
  }
}
