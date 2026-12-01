import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

import type { AgentAccess } from "../lib/agent-request.ts";

export const MAX_DRIVES_PER_WORKSPACE = 100;

export const MAX_AGENTS_PER_WORKSPACE = 100;

export const LAST_CONNECTED_GRANULARITY_MS = 60 * 1000;

export const FIRST_GENERATION = 1;

export const WEBHOOK_MEMORY_MS = 10 * 60 * 1000;

/**
 * In a shared Workspace, `previousKeys` holds each earlier Workspace Key encrypted under the
 * next one, oldest first
 */
export type StoredWorkspace =
  | {
      workspaceId: string;
      personal: true;
      generation: number;
      wrappedKey: Hex;
    }
  | {
      workspaceId: string;
      personal: false;
      generation: number;
      needsGeneration?: boolean;
      previousKeys?: Hex[];
    };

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
      previousKeys: Hex[];
      needsGeneration: boolean;
    };

export type NewWorkspaceGeneration = {
  generation: number;
  previousKey: Hex;
  members: { userId: string; sealedKey: Hex }[];
};

export type AddWorkspaceGenerationResult = {
  outcome: "added" | "not_found" | "old_generation" | "members_changed";
};

export type RemovedMember = { drives: Hex[]; nextGeneration: number | null };

export type CreateWorkspaceResult =
  | { outcome: "created" | "exists"; workspace: WorkspaceRecord }
  | { outcome: "taken" };

export type SealForMemberResult = { outcome: "sealed" | "not_found" | "old_generation" };

export type AddDriveResult =
  | { outcome: "added"; nextGeneration: number | null }
  | { outcome: "not_found" | "old_generation" | "full" };

export type AgentDrive = { driveId: Hex; access: AgentAccess };

export type AgentSummary = {
  agentId: Hex;
  workspaceId: string;
  name: string;
  publicKey: Hex;
  drives: AgentDrive[];
  createdAt: number;
  lastConnectedAt: number | null;
};

export type AgentRecord = AgentSummary & {
  apiKeyId: string;
  keyHash: Hex;
};

export type AddAgentResult = { outcome: "added" | "not_found" | "full" };

const KEY = "workspace";
const DRIVE_PREFIX = "drive:";
const AGENT_PREFIX = "agent:";
const MEMBER_PREFIX = "member:";
const WEBHOOK_PREFIX = "webhook:";
const JOINED_PREFIX = "joined:";

type MemberKey = { generation: number; sealedKey: Hex };

/** One Workspace's keys, Drives, Agents and Members' sealed keys. One instance per Workspace ID */
export class WorkspaceState extends DurableObject<CloudflareBindings> {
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

  get(): StoredWorkspace | null {
    return this.ctx.storage.kv.get<StoredWorkspace>(KEY) ?? null;
  }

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

  members(): string[] {
    return Array.from(this.ctx.storage.kv.list({ prefix: MEMBER_PREFIX }), ([key]) =>
      key.slice(MEMBER_PREFIX.length),
    );
  }

  /**
   * Forgets the Workspace Key sealed to `userId`. If they had one, a shared Workspace then needs a
   * new generation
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
    return { drives: this.drives(), nextGeneration: needed ? stored.generation + 1 : null };
  }

  /**
   * Keeps the next generation only if the Workspace needs one, is at the generation before, and it
   * is sealed to exactly the kept Members still in `members`. Other Members' keys are forgotten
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

  /** Returns false if the Clerk webhook `messageId` was taken within `WEBHOOK_MEMORY_MS` */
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

  releaseWebhook(messageId: string): void {
    this.ctx.storage.kv.delete(WEBHOOK_PREFIX + messageId);
  }

  /**
   * The first Admin's app to seal the Workspace Key to `userId` at a generation wins. Later seals
   * change nothing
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

  markJoined(userId: string): void {
    const stored = this.get();
    if (stored === null || stored.personal) {
      return;
    }
    if (this.#memberKey(userId)?.generation !== stored.generation) {
      this.ctx.storage.kv.put(JOINED_PREFIX + userId, true);
    }
  }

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

  drives(): Hex[] {
    return Array.from(this.ctx.storage.kv.list({ prefix: DRIVE_PREFIX }), ([key]) =>
      key.slice(DRIVE_PREFIX.length),
    ) as Hex[];
  }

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

  hasRoomForAgent(): boolean {
    return this.#agentKeys().length < MAX_AGENTS_PER_WORKSPACE;
  }

  agents(): AgentRecord[] {
    return Array.from(
      this.ctx.storage.kv.list<AgentRecord>({ prefix: AGENT_PREFIX }),
      ([, agent]) => agent,
    );
  }

  /** Records the Agent's last connection at most once per `LAST_CONNECTED_GRANULARITY_MS` */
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
