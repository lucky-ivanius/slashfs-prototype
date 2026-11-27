/**
 * One Workspace's state (SPEC §4.2, ADR-0016): its Workspace Key, as the Coordinator can't
 * open it, its Drive Key Generation, and the IDs of its Drives. One instance per Workspace
 * ID. A personal Workspace's ID is its account's Clerk user ID, and its Workspace Key is
 * wrapped under that account's Master Key. A shared Workspace's ID is its Clerk
 * Organization's, and its Workspace Key is sealed with HPKE to each Member's public key, one
 * sealed key per Member. Who is a Member is Clerk's to say, not this object's: it hands a
 * sealed key only to a caller the Worker has checked.
 *
 * Each Drive's own state lives in its {@link DriveState}, which records the Workspace it
 * belongs to and is the one to ask. The list here only says where to look: an ID can outlive
 * a Drive creation that failed half-way, so readers check each Drive and skip the ones that
 * aren't this Workspace's.
 *
 * It also keeps the Workspace's Agents (ADR-0018): each one's name, public key, Drives and
 * their access, the Clerk API key it signs in with, and when it last connected. Each Drive's
 * {@link DriveState} keeps the Drive Key sealed to each of its Agents.
 *
 * A Member who accepted an invitation (ADR-0022), or whom Clerk counts but who has no key, is
 * recorded as *joined*: waiting for an Admin's app to seal the Workspace Key to them.
 * {@link WorkspaceState.sealForMember} keeps the first seal at the Workspace's generation.
 *
 * Removing a Member (ADR-0017) forgets their sealed Workspace Key and marks a shared
 * Workspace as needing a new generation of its Workspace Key. A remaining Member's app makes
 * it: a fresh Workspace Key sealed to every Member left, which holds the previous one
 * encrypted under it (its *previous key*), so the newest opens every older one.
 * {@link WorkspaceState.addGeneration} keeps it only if the Workspace still needs it and is
 * at the generation before, so two apps making it at once leave exactly one. The Workspace
 * also remembers the Clerk webhooks it took for a while, so one sent again is refused.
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

/** The generation a new Workspace, or a new Drive, starts at. */
export const FIRST_GENERATION = 1;

/**
 * How long a Clerk webhook's ID is remembered. Clerk's signature check refuses one sent more
 * than 5 minutes either side of now, so twice that covers every one it lets through.
 */
export const WEBHOOK_MEMORY_MS = 10 * 60 * 1000;

/** A Workspace as the Coordinator keeps it. */
export type StoredWorkspace =
  | {
      workspaceId: string;
      personal: true;
      /** The current Drive Key Generation, from 1. */
      generation: number;
      /** The Workspace Key, wrapped under the account's Master Key. */
      wrappedKey: Hex;
    }
  | {
      workspaceId: string;
      personal: false;
      /** The current generation of the Workspace Key, from 1. */
      generation: number;
      /** Whether a Member was removed since `generation` was made. */
      needsGeneration?: boolean;
      /**
       * Each earlier Workspace Key, encrypted under the Workspace Key of the generation after
       * it, oldest first. Missing or empty at the first generation.
       */
      previousKeys?: Hex[];
    };

/**
 * A Workspace as one of its Members sees it: a personal one with its Workspace Key wrapped
 * under their Master Key, a shared one with the Workspace Key sealed to their public key, or
 * null until an Admin has sealed it to them.
 */
export type WorkspaceRecord =
  | {
      workspaceId: string;
      personal: true;
      generation: number;
      wrappedKey: Hex;
      previousKeys: Hex[];
      needsGeneration: boolean;
    }
  | {
      workspaceId: string;
      personal: false;
      generation: number;
      sealedKey: Hex | null;
      /** As in {@link StoredWorkspace}: the older Workspace Keys, each under the one after it. */
      previousKeys: Hex[];
      /** Whether a Member's app should make the next generation. */
      needsGeneration: boolean;
    };

/** A new generation of a shared Workspace's Workspace Key, as a Member's app made it. */
export type NewWorkspaceGeneration = {
  /** The Workspace's generation plus 1. */
  generation: number;
  /** The Workspace's current Workspace Key, encrypted under the new one. */
  previousKey: Hex;
  /** The new Workspace Key sealed to each Member, by Clerk user ID. */
  members: { userId: string; sealedKey: Hex }[];
};

/**
 * - `added`: the Workspace is at the new generation.
 * - `not_found`: the Workspace isn't set up, or is a personal one, which has no Members to
 *   remove.
 * - `old_generation`: the Workspace needs no new generation, or is not at the one before:
 *   another app made it first. Nothing changed.
 * - `members_changed`: the generation isn't sealed to exactly the Members the Workspace keeps
 *   a key for. Nothing changed.
 */
export type AddWorkspaceGenerationResult = {
  outcome: "added" | "not_found" | "old_generation" | "members_changed";
};

/**
 * What removing a Member left to do: the Workspace's Drives, and the generation of the
 * Workspace Key the next generation of each Drive's key must be wrapped under, or null if
 * none is needed.
 */
export type RemovedMember = { drives: Hex[]; nextGeneration: number | null };

/**
 * - `created`: the Workspace is new, at the first generation.
 * - `exists`: it was set up already with this key, so a retry changes nothing.
 * - `taken`: it was set up already with another key, which it keeps.
 */
export type CreateWorkspaceResult =
  | { outcome: "created" | "exists"; workspace: WorkspaceRecord }
  | { outcome: "taken" };

/**
 * - `sealed`: the Member has a sealed Workspace Key at the Workspace's generation: this one,
 *   or one an Admin's app sealed first.
 * - `not_found`: the Workspace isn't set up, or is a personal one, which has no Members to
 *   seal to.
 * - `old_generation`: the key was sealed for another generation than the Workspace's, or the
 *   Workspace needs a new one, which a removed Member's key would open. Nothing changed.
 */
export type SealForMemberResult = { outcome: "sealed" | "not_found" | "old_generation" };

/**
 * - `added`: the Drive is listed in the Workspace.
 * - `not_found`: the Workspace isn't set up yet.
 * - `old_generation`: the Drive Key was wrapped for another generation than the
 *   Workspace's, so its Members couldn't open it. Nothing changed.
 * - `full`: the Workspace has {@link MAX_DRIVES_PER_WORKSPACE} other Drives.
 *
 * `nextGeneration` is the generation of the Workspace Key the Drive's next key must be
 * wrapped under, while a removed Member still has the current one, or null.
 */
export type AddDriveResult =
  | { outcome: "added"; nextGeneration: number | null }
  | { outcome: "not_found" | "old_generation" | "full" };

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
const MEMBER_PREFIX = "member:";
const WEBHOOK_PREFIX = "webhook:";
const JOINED_PREFIX = "joined:";

/** A Member's sealed Workspace Key, and the generation it holds. */
type MemberKey = { generation: number; sealedKey: Hex };

export class WorkspaceState extends DurableObject<CloudflareBindings> {
  /** Sets up the personal Workspace of `userId`, whose ID this instance is named by. */
  createPersonal(userId: string, wrappedKey: Hex): CreateWorkspaceResult {
    const stored = this.get();
    if (stored === null) {
      const workspace: Extract<StoredWorkspace, { personal: true }> = {
        workspaceId: userId,
        personal: true,
        generation: FIRST_GENERATION,
        wrappedKey,
      };
      this.ctx.storage.kv.put<StoredWorkspace>(KEY, workspace);
      return {
        outcome: "created",
        workspace: { ...workspace, previousKeys: [], needsGeneration: false },
      };
    }
    return stored.personal && stored.wrappedKey === wrappedKey
      ? { outcome: "exists", workspace: { ...stored, previousKeys: [], needsGeneration: false } }
      : { outcome: "taken" };
  }

  /**
   * Sets up the shared Workspace `workspaceId`, whose ID this instance is named by, at the
   * first generation, with the Workspace Key sealed to the Admin `userId` who made it.
   */
  createShared(workspaceId: string, userId: string, sealedKey: Hex): CreateWorkspaceResult {
    const stored = this.get();
    if (stored === null) {
      this.ctx.storage.kv.put<StoredWorkspace>(KEY, {
        workspaceId,
        personal: false,
        generation: FIRST_GENERATION,
      });
      this.#putMemberKey(userId, { generation: FIRST_GENERATION, sealedKey });
      const workspace = this.forMember(userId);
      return workspace === null ? { outcome: "taken" } : { outcome: "created", workspace };
    }
    const mine = this.#memberKey(userId);
    if (stored.personal || mine?.sealedKey !== sealedKey) {
      return { outcome: "taken" };
    }
    const workspace = this.forMember(userId);
    return workspace === null ? { outcome: "taken" } : { outcome: "exists", workspace };
  }

  /** The Workspace, or null before it is set up. */
  get(): StoredWorkspace | null {
    return this.ctx.storage.kv.get<StoredWorkspace>(KEY) ?? null;
  }

  /**
   * The Workspace as the Member `userId` sees it, or null before it is set up. A shared
   * Workspace's key is null for a Member no Admin has sealed the current generation to.
   */
  forMember(userId: string): WorkspaceRecord | null {
    const stored = this.get();
    if (stored === null) {
      return null;
    }
    if (stored.personal) {
      return { ...stored, previousKeys: [], needsGeneration: false };
    }
    const key = this.#memberKey(userId);
    return {
      workspaceId: stored.workspaceId,
      personal: false,
      generation: stored.generation,
      sealedKey: key?.generation === stored.generation ? key.sealedKey : null,
      previousKeys: stored.previousKeys ?? [],
      needsGeneration: stored.needsGeneration ?? false,
    };
  }

  /** The Members the Workspace keeps a sealed Workspace Key for, in user ID order. */
  members(): string[] {
    return Array.from(this.ctx.storage.kv.list({ prefix: MEMBER_PREFIX }), ([key]) =>
      key.slice(MEMBER_PREFIX.length),
    );
  }

  /**
   * Forgets the Workspace Key sealed to `userId`, who is no longer a Member. If one was
   * sealed to them, a shared Workspace then needs a new generation (ADR-0017).
   */
  removeMember(userId: string): RemovedMember {
    const stored = this.get();
    if (stored === null || stored.personal) {
      return { drives: [], nextGeneration: null };
    }
    const key = MEMBER_PREFIX + userId;
    const hadKey = this.ctx.storage.kv.get(key) !== undefined;
    this.ctx.storage.kv.delete(key);
    this.ctx.storage.kv.delete(JOINED_PREFIX + userId);
    const needed = (stored.needsGeneration ?? false) || hadKey;
    if (needed && stored.needsGeneration !== true) {
      this.ctx.storage.kv.put<StoredWorkspace>(KEY, { ...stored, needsGeneration: true });
    }
    // Asked again, as when the webhook is retried, it says the same, so every Drive is marked.
    return { drives: this.drives(), nextGeneration: needed ? stored.generation + 1 : null };
  }

  /**
   * Keeps the next generation of the Workspace Key, if the Workspace needs one, is still at
   * the generation before, and it is sealed to exactly `members`: those of {@link members}
   * whom Clerk still counts as Members. The keys kept for anyone else are forgotten.
   */
  addGeneration(
    next: NewWorkspaceGeneration,
    members: readonly string[],
  ): AddWorkspaceGenerationResult {
    const stored = this.get();
    if (stored === null || stored.personal) {
      return { outcome: "not_found" };
    }
    if (stored.needsGeneration !== true || next.generation !== stored.generation + 1) {
      return { outcome: "old_generation" };
    }
    const kept = this.members();
    const expected = new Set(members.filter((id) => kept.includes(id)));
    const sealedTo = new Set(next.members.map((m) => m.userId));
    if (expected.size !== sealedTo.size || [...expected].some((id) => !sealedTo.has(id))) {
      return { outcome: "members_changed" };
    }
    for (const id of kept.filter((id) => !sealedTo.has(id))) {
      this.ctx.storage.kv.delete(MEMBER_PREFIX + id);
    }
    for (const { userId, sealedKey } of next.members) {
      this.#putMemberKey(userId, { generation: next.generation, sealedKey });
    }
    this.ctx.storage.kv.put<StoredWorkspace>(KEY, {
      workspaceId: stored.workspaceId,
      personal: false,
      generation: next.generation,
      needsGeneration: false,
      previousKeys: [...(stored.previousKeys ?? []), next.previousKey],
    });
    return { outcome: "added" };
  }

  /**
   * Records that the Clerk webhook `messageId` is being taken at `now`, unless it was within
   * {@link WEBHOOK_MEMORY_MS}. Returns whether it is new. Older records are forgotten.
   */
  claimWebhook(messageId: string, now: number): boolean {
    for (const [key, at] of this.ctx.storage.kv.list<number>({ prefix: WEBHOOK_PREFIX })) {
      if (now - at > WEBHOOK_MEMORY_MS) {
        this.ctx.storage.kv.delete(key);
      }
    }
    const key = WEBHOOK_PREFIX + messageId;
    if (this.ctx.storage.kv.get(key) !== undefined) {
      return false;
    }
    this.ctx.storage.kv.put(key, now);
    return true;
  }

  /** Forgets the webhook `messageId`, which failed to be taken, so Clerk's retry is taken. */
  releaseWebhook(messageId: string): void {
    this.ctx.storage.kv.delete(WEBHOOK_PREFIX + messageId);
  }

  /**
   * Keeps the Workspace Key, sealed to the Member `userId` for `generation`, unless they have
   * one at that generation already: the first Admin's app to seal it wins. They are no longer
   * waiting for it then.
   */
  sealForMember(userId: string, generation: number, sealedKey: Hex): SealForMemberResult {
    const stored = this.get();
    if (stored === null || stored.personal) {
      return { outcome: "not_found" };
    }
    if (generation !== stored.generation || stored.needsGeneration === true) {
      return { outcome: "old_generation" };
    }
    if (this.#memberKey(userId)?.generation !== generation) {
      this.#putMemberKey(userId, { generation, sealedKey });
    }
    this.ctx.storage.kv.delete(JOINED_PREFIX + userId);
    return { outcome: "sealed" };
  }

  /**
   * Records that `userId`, whom Clerk counts as a Member, waits for the Workspace Key, unless
   * they have it at the Workspace's generation. Nothing happens before the Workspace is set
   * up, or for a personal one.
   */
  markJoined(userId: string): void {
    const stored = this.get();
    if (stored === null || stored.personal) {
      return;
    }
    if (this.#memberKey(userId)?.generation !== stored.generation) {
      this.ctx.storage.kv.put(JOINED_PREFIX + userId, true);
    }
  }

  /**
   * The joined Members still waiting for the Workspace Key at its generation, in user ID
   * order. The Worker checks Clerk still counts them before an Admin seals to them.
   */
  newMembers(): string[] {
    const stored = this.get();
    if (stored === null || stored.personal) {
      return [];
    }
    return Array.from(this.ctx.storage.kv.list({ prefix: JOINED_PREFIX }), ([key]) =>
      key.slice(JOINED_PREFIX.length),
    ).filter((id) => this.#memberKey(id)?.generation !== stored.generation);
  }

  #memberKey(userId: string): MemberKey | undefined {
    return this.ctx.storage.kv.get<MemberKey>(MEMBER_PREFIX + userId);
  }

  #putMemberKey(userId: string, key: MemberKey): void {
    this.ctx.storage.kv.put<MemberKey>(MEMBER_PREFIX + userId, key);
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
    const nextGeneration =
      !workspace.personal && workspace.needsGeneration === true ? workspace.generation + 1 : null;
    const key = DRIVE_PREFIX + driveId;
    if (this.ctx.storage.kv.get(key) !== undefined) {
      return { outcome: "added", nextGeneration };
    }
    if (this.drives().length >= MAX_DRIVES_PER_WORKSPACE) {
      return { outcome: "full" };
    }
    this.ctx.storage.kv.put(key, true);
    return { outcome: "added", nextGeneration };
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
