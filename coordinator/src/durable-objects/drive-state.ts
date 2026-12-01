import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

import type { AgentAccess, AgentDriveGrant } from "../lib/agent-request.ts";
import { type Head, type MoveHeadRequest, sameHead } from "../lib/drive-request.ts";

type LiveMessage =
  | { type: "current"; head: Head | null }
  | { type: "head"; head: Head }
  | { type: "generation"; generation: number; needsGeneration: boolean }
  | { type: "removed" };

/**
 * Names the caller of a Live Sync socket. Only the Worker sets it, so it can't come from a
 * client
 */
export const LIVE_CALLER_HEADER = "x-slashfs-caller";

export function agentTag(agentId: Hex): string {
  return `agent:${agentId}`;
}

export const REMOVED_CLOSE_CODE = 4001;

export type DriveAgent = { agentId: Hex; publicKey: Hex };

export type DriveRecord = {
  workspaceId: string;
  driveId: Hex;
  generation: number;
  workspaceGeneration: number;
  wrappedKey: Hex;
  previousKeys: Hex[];
  needsGeneration: boolean;
  agents: DriveAgent[];
  head: Head | null;
};

export type AgentDriveRecord = {
  workspaceId: string;
  driveId: Hex;
  access: AgentAccess;
  generation: number;
  sealedKey: Hex;
  previousKeys: Hex[];
  head: Head | null;
};

export type NewGeneration = {
  generation: number;
  workspaceGeneration: number;
  wrappedKey: Hex;
  previousKey: Hex;
  agents: { agentId: Hex; sealedKey: Hex }[];
};

export type AddGenerationResult =
  | { outcome: "added"; drive: DriveRecord }
  | { outcome: "not_found" | "old_generation" | "agents_changed" | "old_workspace_key" };

export type Reachable = readonly string[];

export type Mover = { kind: "member"; reachable: Reachable } | { kind: "agent"; agentId: Hex };

export type GrantResult = { outcome: "granted" | "not_found" | "old_generation" };

export type CreateResult =
  | { outcome: "created" | "exists"; drive: DriveRecord }
  | { outcome: "taken"; yours: boolean };

export type MoveResult =
  | { outcome: "moved"; head: Head }
  | { outcome: "conflict"; head: Head | null }
  | { outcome: "not_found" | "read_only" | "old_generation" };

type Stored = Pick<DriveRecord, "driveId" | "wrappedKey" | "head"> &
  Partial<
    Pick<
      DriveRecord,
      "workspaceId" | "generation" | "workspaceGeneration" | "previousKeys" | "needsGeneration"
    >
  > & {
    minWorkspaceGeneration?: number;
  };

type Grant = Omit<AgentDriveGrant, "driveId"> & { publicKey?: Hex };

const KEY = "drive";
const AGENT_PREFIX = "agent:";

const FIRST_DRIVE_GENERATION = 1;

/**
 * One Drive's wrapped key, Head, Agent grants and Live Sync sockets. Methods act only for callers
 * who reach the Drive's Workspace or hold a grant on it
 */
export class DriveState extends DurableObject<CloudflareBindings> {
  create(
    workspaceId: string,
    driveId: Hex,
    workspaceGeneration: number,
    wrappedKey: Hex,
  ): CreateResult {
    const stored = this.#stored();
    if (stored === undefined) {
      const drive: DriveRecord = {
        workspaceId,
        driveId,
        generation: FIRST_DRIVE_GENERATION,
        workspaceGeneration,
        wrappedKey,
        previousKeys: [],
        needsGeneration: false,
        agents: [],
        head: null,
      };
      this.ctx.storage.kv.put<Stored>(KEY, storedOf(drive));
      return { outcome: "created", drive };
    }
    const yours = stored.workspaceId === workspaceId;
    const drive = this.#drive();
    if (yours && drive !== null && stored.wrappedKey === wrappedKey) {
      return { outcome: "exists", drive };
    }
    return { outcome: "taken", yours };
  }

  get(reachable: Reachable): DriveRecord | null {
    return this.#reached(reachable);
  }

  getForAgent(agentId: Hex): AgentDriveRecord | null {
    const drive = this.#drive();
    const grant = this.#grant(agentId);
    if (drive === null || grant === undefined) {
      return null;
    }
    const { workspaceId, driveId, previousKeys, head } = drive;
    const { access, generation, sealedKey } = grant;
    return { workspaceId, driveId, access, generation, sealedKey, previousKeys, head };
  }

  grantAgent(
    workspaceId: string,
    agentId: Hex,
    publicKey: Hex,
    grant: AgentDriveGrant,
  ): GrantResult {
    const drive = this.#drive();
    if (drive === null || drive.workspaceId !== workspaceId) {
      return { outcome: "not_found" };
    }
    if (grant.generation !== drive.generation) {
      return { outcome: "old_generation" };
    }
    const { access, generation, sealedKey } = grant;
    this.ctx.storage.kv.put<Grant>(AGENT_PREFIX + agentId, {
      access,
      generation,
      sealedKey,
      publicKey,
    });
    return { outcome: "granted" };
  }

  revokeAgent(agentId: Hex): void {
    this.ctx.storage.kv.delete(AGENT_PREFIX + agentId);
    for (const ws of this.ctx.getWebSockets(agentTag(agentId))) {
      try {
        ws.close(REMOVED_CLOSE_CODE, "the Agent was removed");
      } catch {}
    }
  }

  /**
   * Revokes the Agent and marks the Drive as needing a new Drive Key Generation. `publicKeys` fill
   * in grants stored without one
   */
  removeAgent(agentId: Hex, publicKeys: readonly DriveAgent[]): void {
    this.revokeAgent(agentId);
    for (const { agentId: id, publicKey } of publicKeys) {
      const grant = this.#grant(id);
      if (grant !== undefined && grant.publicKey === undefined) {
        this.ctx.storage.kv.put<Grant>(AGENT_PREFIX + id, { ...grant, publicKey });
      }
    }
    const stored = this.#stored();
    if (stored === undefined || stored.needsGeneration === true) {
      return;
    }
    this.ctx.storage.kv.put<Stored>(KEY, { ...stored, needsGeneration: true });
    const drive = this.#drive();
    if (drive !== null) {
      this.#broadcast(generationMessage(drive));
    }
  }

  /**
   * Sends `removed` to `userId`'s Live Sync sockets and closes them. With
   * `nextWorkspaceGeneration`, the Drive also needs a new Drive Key Generation under that key
   */
  removeMember(workspaceId: string, userId: string, nextWorkspaceGeneration: number | null): void {
    const stored = this.#stored();
    if (stored === undefined || stored.workspaceId !== workspaceId) {
      return;
    }
    const removed = JSON.stringify({ type: "removed" } satisfies LiveMessage);
    for (const ws of this.ctx.getWebSockets(userId)) {
      try {
        ws.send(removed);
        ws.close(REMOVED_CLOSE_CODE, "removed from the Workspace");
      } catch {}
    }
    if (nextWorkspaceGeneration !== null) {
      this.requireWorkspaceGeneration(nextWorkspaceGeneration);
    }
  }

  /**
   * Marks the Drive as needing a new Drive Key Generation wrapped under `workspaceGeneration` or
   * later. Marking it again changes nothing
   */
  requireWorkspaceGeneration(workspaceGeneration: number): void {
    const stored = this.#stored();
    if (stored === undefined) {
      return;
    }
    const min = Math.max(
      stored.minWorkspaceGeneration ?? FIRST_DRIVE_GENERATION,
      workspaceGeneration,
    );
    if (stored.needsGeneration === true && stored.minWorkspaceGeneration === min) {
      return;
    }
    this.ctx.storage.kv.put<Stored>(KEY, {
      ...stored,
      needsGeneration: true,
      minWorkspaceGeneration: min,
    });
    const drive = this.#drive();
    if (drive !== null) {
      this.#broadcast(generationMessage(drive));
    }
  }

  /**
   * Stores the next Drive Key Generation only if the Drive needs one, it is sealed to exactly the
   * Drive's Agents, and it is wrapped under a Workspace Key no removed Member has
   */
  addGeneration(reachable: Reachable, next: NewGeneration): AddGenerationResult {
    const drive = this.#reached(reachable);
    if (drive === null) {
      return { outcome: "not_found" };
    }
    if (!drive.needsGeneration || next.generation !== drive.generation + 1) {
      return { outcome: "old_generation" };
    }
    const min = Math.max(
      drive.workspaceGeneration,
      this.#stored()?.minWorkspaceGeneration ?? FIRST_DRIVE_GENERATION,
    );
    if (next.workspaceGeneration < min) {
      return { outcome: "old_workspace_key" };
    }
    const grants = this.#grants().filter(([, grant]) => grant.publicKey !== undefined);
    const sealedTo = new Map(next.agents.map((a) => [a.agentId, a.sealedKey]));
    if (sealedTo.size !== grants.length || grants.some(([id]) => !sealedTo.has(id))) {
      return { outcome: "agents_changed" };
    }
    for (const [agentId, grant] of grants) {
      this.ctx.storage.kv.put<Grant>(AGENT_PREFIX + agentId, {
        ...grant,
        generation: next.generation,
        sealedKey: sealedTo.get(agentId) as Hex,
      });
    }
    const stored: Stored = {
      workspaceId: drive.workspaceId,
      driveId: drive.driveId,
      generation: next.generation,
      workspaceGeneration: next.workspaceGeneration,
      wrappedKey: next.wrappedKey,
      previousKeys: [...drive.previousKeys, next.previousKey],
      needsGeneration: false,
      head: drive.head,
    };
    this.ctx.storage.kv.put<Stored>(KEY, stored);
    const added = this.#drive() as DriveRecord;
    this.#broadcast(generationMessage(added));
    return { outcome: "added", drive: added };
  }

  /**
   * Moves the Head by compare-and-swap from `expected`. A Commit sealed with another Drive Key
   * Generation is refused before the Head is compared
   */
  moveHead(mover: Mover, { expected, head, generation }: MoveHeadRequest): MoveResult {
    const stored = this.#reachedBy(mover);
    if (stored === null) {
      return { outcome: "not_found" };
    }
    if (mover.kind === "agent" && this.#grant(mover.agentId)?.access !== "read_write") {
      return { outcome: "read_only" };
    }
    if (generation !== stored.generation) {
      return { outcome: "old_generation" };
    }
    if (!sameHead(stored.head, expected)) {
      return { outcome: "conflict", head: stored.head };
    }
    this.ctx.storage.kv.put<Stored>(KEY, { ...(this.#stored() as Stored), head });
    this.#broadcast({ type: "head", head });
    return { outcome: "moved", head };
  }

  /**
   * Accepts a Live Sync socket, tagged with the caller. The Worker must check the caller reaches
   * the Drive first
   */
  override fetch(request: Request): Response {
    const drive = this.#drive();
    const caller = request.headers.get(LIVE_CALLER_HEADER);
    if (drive === null || caller === null) {
      return new Response(null, { status: 404 });
    }
    const [client, server] = Object.values(new WebSocketPair());
    this.ctx.acceptWebSocket(server, [caller]);
    server.send(JSON.stringify(current(drive)));
    server.send(JSON.stringify(generationMessage(drive)));
    return new Response(null, { status: 101, webSocket: client });
  }

  override webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): void {
    if (typeof message !== "string" || !isAsk(message)) {
      return;
    }
    const drive = this.#drive();
    if (drive !== null) {
      ws.send(JSON.stringify(current(drive)));
    }
  }

  override webSocketClose(ws: WebSocket, code: number, reason: string): void {
    if (code >= 1000 && code < 5000 && ![1004, 1005, 1006, 1015].includes(code)) {
      ws.close(code, reason);
    } else {
      ws.close();
    }
  }

  #broadcast(message: LiveMessage): void {
    const text = JSON.stringify(message);
    for (const ws of this.ctx.getWebSockets()) {
      try {
        ws.send(text);
      } catch {}
    }
  }

  #reachedBy(mover: Mover): DriveRecord | null {
    if (mover.kind === "member") {
      return this.#reached(mover.reachable);
    }
    return this.#grant(mover.agentId) === undefined ? null : this.#drive();
  }

  #grant(agentId: Hex): Grant | undefined {
    return this.ctx.storage.kv.get<Grant>(AGENT_PREFIX + agentId);
  }

  #grants(): [Hex, Grant][] {
    return Array.from(this.ctx.storage.kv.list<Grant>({ prefix: AGENT_PREFIX }), ([key, grant]) => [
      key.slice(AGENT_PREFIX.length) as Hex,
      grant,
    ]);
  }

  #withAgents(drive: DriveRecord): DriveRecord {
    if (!drive.needsGeneration) {
      return drive;
    }
    const agents = this.#grants().flatMap(([agentId, grant]) =>
      grant.publicKey === undefined ? [] : [{ agentId, publicKey: grant.publicKey }],
    );
    return { ...drive, agents };
  }

  #reached(reachable: Reachable): DriveRecord | null {
    const drive = this.#drive();
    return drive !== null && reachable.includes(drive.workspaceId) ? drive : null;
  }

  #drive(): DriveRecord | null {
    const stored = this.#stored();
    const drive = stored === undefined ? null : record(stored);
    return drive === null ? null : this.#withAgents(drive);
  }

  #stored(): Stored | undefined {
    return this.ctx.storage.kv.get<Stored>(KEY);
  }
}

function current(drive: DriveRecord): LiveMessage {
  return { type: "current", head: drive.head };
}

function generationMessage(drive: DriveRecord): LiveMessage {
  return {
    type: "generation",
    generation: drive.generation,
    needsGeneration: drive.needsGeneration,
  };
}

function storedOf(drive: DriveRecord): Stored {
  const { agents: _agents, ...stored } = drive;
  return stored;
}

function isAsk(message: string): boolean {
  try {
    const parsed: unknown = JSON.parse(message);
    return typeof parsed === "object" && parsed !== null && "type" in parsed
      ? parsed.type === "ask"
      : false;
  } catch {
    return false;
  }
}

function record(stored: Stored): DriveRecord | null {
  const { workspaceId, driveId, generation, wrappedKey, head } = stored;
  if (workspaceId === undefined || generation === undefined) {
    return null;
  }
  return {
    workspaceId,
    driveId,
    generation,
    workspaceGeneration: stored.workspaceGeneration ?? FIRST_DRIVE_GENERATION,
    wrappedKey,
    previousKeys: stored.previousKeys ?? [],
    needsGeneration: stored.needsGeneration ?? false,
    agents: [],
    head,
  };
}
