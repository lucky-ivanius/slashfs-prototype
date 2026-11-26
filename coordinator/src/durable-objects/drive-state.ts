/**
 * One Drive's state (SPEC §4.2, ADR-0003): the Workspace it belongs to, its Drive Key wrapped
 * under the Workspace Key for one Drive Key Generation, and its Head. One instance per
 * Drive ID.
 *
 * The Coordinator never sees plaintext: the wrapped key is sealed on a Member's Mac, and the
 * Head is only a location on 0G. Every method takes the Workspaces the caller can reach and
 * acts only if the Drive's is one of them, so no route can hand one Workspace's Drive to
 * someone outside it. A Drive made before Workspaces has none, and nobody reaches it.
 *
 * Several writers may Commit to one Drive at once (SPEC §5.6, ADR-0014). The Head moves only
 * by compare-and-swap: a writer whose swap loses merges its Commit onto the new Head and
 * tries again. Each method reads and writes storage with no `await` in between, so two calls
 * can't interleave and a stale Head can't win.
 *
 * The Drive's Agents (ADR-0018) each have a grant here: their access, read-only or
 * read-write, their public key, and the Drive Key sealed to it for one Drive Key
 * Generation. An Agent reaches only the Drives it has a grant on, and only a read-write
 * Agent moves the Head.
 *
 * Drive Key Generations (ADR-0017): removing an Agent marks the Drive as needing a new
 * generation. A Member's app makes it: the new Drive Key wrapped under the Workspace Key, the
 * previous Drive Key encrypted under the new one (its *previous key*), and the new key
 * sealed to every remaining Agent. {@link DriveState.addGeneration} stores it only if the
 * Drive is still at the generation before it and needs a new one, so two apps making it at
 * once leave exactly one. A Head move names the generation its Commit was sealed with, and
 * one sealed with another is refused.
 *
 * Removing a Member of the Drive's Workspace (ADR-0017) closes their Live Sync sockets, after
 * telling them `{ "type": "removed" }`, and marks the Drive as needing a new generation too.
 * Its Drive Key must then be wrapped under the Workspace Key the Workspace makes next, which
 * the removed Member never gets, so {@link DriveState.addGeneration} refuses one wrapped
 * under an older Workspace Key. Each Drive records which generation of the Workspace Key its
 * newest Drive Key is wrapped under.
 *
 * Live Sync (SPEC §5.6): every mount of the Drive keeps a WebSocket here, accepted through
 * {@link DriveState.fetch} once the Worker has checked the caller reaches the Drive. Each
 * socket hears, in the order they happened:
 *
 * - `{ "type": "current", "head": <Head or null> }`: the Head now. Sent first on every
 *   socket, and again whenever the mount sends `{ "type": "ask" }`.
 * - `{ "type": "head", "head": <Head> }`: the Head moved, sent on every move.
 * - `{ "type": "generation", "generation": <n>, "needsGeneration": <bool> }`: the Drive Key
 *   Generation now, and whether a Member's app should make the next one. Sent after the
 *   first `current`, and whenever either changes.
 *
 * Messages go out in the order the Head moved, so a mount that asks for the Head after its
 * own Commit knows every message after the answer is newer. The sockets hibernate: they stay
 * open while the object is out of memory, and Cloudflare answers pings without waking it.
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

import type { AgentAccess, AgentDriveGrant } from "../lib/agent-request.ts";
import { type Head, type MoveHeadRequest, sameHead } from "../lib/drive-request.ts";

/** What Live Sync sends a mount. */
type LiveMessage =
  | { type: "current"; head: Head | null }
  | { type: "head"; head: Head }
  | { type: "generation"; generation: number; needsGeneration: boolean }
  | { type: "removed" };

/**
 * The header the Worker names the caller in when it hands the Durable Object a Live Sync
 * socket: a Clerk user ID, or {@link agentTag} of an Agent ID. Only the Worker can reach the
 * object, so the header can't come from a client.
 */
export const LIVE_CALLER_HEADER = "x-slashfs-caller";

/** What an Agent's Live Sync sockets are tagged with. */
export function agentTag(agentId: Hex): string {
  return `agent:${agentId}`;
}

/**
 * The close code a Live Sync socket gets when its Agent, or its Member, is removed from the
 * Drive's Workspace.
 */
export const REMOVED_CLOSE_CODE = 4001;

/** An Agent a new Drive Key Generation is to be sealed to. */
export type DriveAgent = { agentId: Hex; publicKey: Hex };

/** A Drive as the Members of its Workspace see it. */
export type DriveRecord = {
  workspaceId: string;
  driveId: Hex;
  /** The Drive Key Generation `wrappedKey` is for, from 1. */
  generation: number;
  /** The generation of the Workspace Key `wrappedKey` is wrapped under, from 1. */
  workspaceGeneration: number;
  wrappedKey: Hex;
  /**
   * Each earlier Drive Key, encrypted under the Drive Key of the generation after it,
   * oldest first. Empty at the first generation.
   */
  previousKeys: Hex[];
  /** Whether someone lost access since `generation` was made. */
  needsGeneration: boolean;
  /** The Agents the next generation is to be sealed to, while it is needed. */
  agents: DriveAgent[];
  head: Head | null;
};

/** A Drive as one of its Agents sees it: its Drive Key sealed to the Agent, not wrapped. */
export type AgentDriveRecord = {
  workspaceId: string;
  driveId: Hex;
  access: AgentAccess;
  /** The Drive Key Generation `sealedKey` holds, from 1. */
  generation: number;
  sealedKey: Hex;
  /** As in {@link DriveRecord}: the older Drive Keys, each under the one after it. */
  previousKeys: Hex[];
  head: Head | null;
};

/** A new Drive Key Generation, as a Member's app made it. */
export type NewGeneration = {
  /** The Drive's generation plus 1. */
  generation: number;
  /** The generation of the Workspace Key `wrappedKey` is wrapped under. */
  workspaceGeneration: number;
  /** The new Drive Key, wrapped under the Workspace Key. */
  wrappedKey: Hex;
  /** The Drive's current Drive Key, encrypted under the new one. */
  previousKey: Hex;
  /** The new Drive Key sealed to each of the Drive's Agents. */
  agents: { agentId: Hex; sealedKey: Hex }[];
};

/**
 * - `added`: the Drive is at the new generation.
 * - `not_found`: the caller reaches no Drive with this ID.
 * - `old_generation`: the Drive is not at the generation before it, or needs no new one:
 *   another app made it first. Nothing changed.
 * - `agents_changed`: the Drive's Agents are not the ones the generation was sealed to.
 *   Nothing changed.
 * - `old_workspace_key`: it is wrapped under a Workspace Key older than a removed Member left
 *   the Workspace with. Nothing changed.
 */
export type AddGenerationResult =
  | { outcome: "added"; drive: DriveRecord }
  | { outcome: "not_found" | "old_generation" | "agents_changed" | "old_workspace_key" };

/** Which Workspaces a caller can reach, by ID. */
export type Reachable = readonly string[];

/**
 * Who asks to move the Head: a Member, with the Workspaces they reach, or an Agent, which
 * reaches the Drive only through a grant on it.
 */
export type Mover = { kind: "member"; reachable: Reachable } | { kind: "agent"; agentId: Hex };

/**
 * - `granted`: the Agent may use the Drive.
 * - `not_found`: the Drive isn't in the Workspace.
 * - `old_generation`: the key was sealed for another generation than the Drive's.
 */
export type GrantResult = { outcome: "granted" | "not_found" | "old_generation" };

/**
 * - `created`: the Drive is new.
 * - `exists`: this Drive was already created in this Workspace with this key, so a retry
 *   changes nothing.
 * - `taken`: the ID belongs to another Workspace's Drive, or to one of this Workspace's own
 *   Drives with another key (`yours`). Nothing changes either way.
 */
export type CreateResult =
  | { outcome: "created" | "exists"; drive: DriveRecord }
  | { outcome: "taken"; yours: boolean };

/**
 * - `moved`: the Head was `expected` and is now the new Head.
 * - `conflict`: the Head had moved on; it is `head`, and nothing changed.
 * - `old_generation`: the Commit was sealed with another Drive Key Generation than the
 *   Drive's; nothing changed.
 * - `not_found`: the caller reaches no Drive with this ID.
 * - `read_only`: the caller is a read-only Agent, which never moves the Head.
 */
export type MoveResult =
  | { outcome: "moved"; head: Head }
  | { outcome: "conflict"; head: Head | null }
  | { outcome: "not_found" | "read_only" | "old_generation" };

/**
 * What is stored. A Drive made before Workspaces lacks the Workspace and generation, one
 * made before generations lacks the chain, and one made before Members could be removed
 * lacks the generation of its Workspace Key, which was the first.
 */
type Stored = Pick<DriveRecord, "driveId" | "wrappedKey" | "head"> &
  Partial<
    Pick<
      DriveRecord,
      "workspaceId" | "generation" | "workspaceGeneration" | "previousKeys" | "needsGeneration"
    >
  > & {
    /**
     * The oldest generation of the Workspace Key the next Drive Key may be wrapped under,
     * set when a Member is removed.
     */
    minWorkspaceGeneration?: number;
  };

/** An Agent's grant, as stored. One made before generations lacks the public key. */
type Grant = Omit<AgentDriveGrant, "driveId"> & { publicKey?: Hex };

const KEY = "drive";
const AGENT_PREFIX = "agent:";

/** The generation a new Drive's key starts at, and a Workspace Key's first. */
const FIRST_DRIVE_GENERATION = 1;

export class DriveState extends DurableObject<CloudflareBindings> {
  /**
   * Creates the Drive in `workspaceId` at the first Drive Key Generation, with its key wrapped
   * under generation `workspaceGeneration` of the Workspace Key, unless this ID is already in
   * use.
   */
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

  /** The Drive, if its Workspace is one of `reachable`. */
  get(reachable: Reachable): DriveRecord | null {
    return this.#reached(reachable);
  }

  /** The Drive, if `agentId` has a grant on it. */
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

  /**
   * Lets the Agent `agentId` of `workspaceId`, whose public key is `publicKey`, use the
   * Drive, with its Drive Key sealed to it.
   */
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

  /** Takes the Agent's grant away, and closes its Live Sync sockets. */
  revokeAgent(agentId: Hex): void {
    this.ctx.storage.kv.delete(AGENT_PREFIX + agentId);
    for (const ws of this.ctx.getWebSockets(agentTag(agentId))) {
      try {
        ws.close(REMOVED_CLOSE_CODE, "the Agent was removed");
      } catch {
        // Already closing.
      }
    }
  }

  /**
   * Takes away the grant of `agentId`, which was removed from the Workspace, and marks the
   * Drive as needing a new Drive Key Generation, which Live Sync tells every mount
   * (ADR-0017). `publicKeys` are the Workspace's remaining Agents' public keys, for grants
   * made before grants kept them.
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
   * Takes `userId`, who was removed from the Drive's Workspace `workspaceId`, off Live Sync,
   * telling each of their sockets first. With `nextWorkspaceGeneration`, the Workspace makes
   * a new Workspace Key, so the Drive needs a new Drive Key Generation wrapped under it, which
   * Live Sync tells every other mount (ADR-0017).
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
      } catch {
        // Already closing.
      }
    }
    if (nextWorkspaceGeneration !== null) {
      this.requireWorkspaceGeneration(nextWorkspaceGeneration);
    }
  }

  /**
   * Marks the Drive as needing a new Drive Key Generation wrapped under generation
   * `workspaceGeneration` of the Workspace Key or a later one, which Live Sync tells every
   * mount. Marking it again changes nothing.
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
   * Stores the next Drive Key Generation, if the Drive needs one and is still at the
   * generation before it, the generation is sealed to exactly the Drive's Agents, and it is
   * wrapped under a Workspace Key no removed Member has.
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
    // The Agents listed to seal to: a grant with no public key belongs to no Agent of the
    // Workspace any more, which can't sign in, so it is left at its generation.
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
   * Moves the Head from `expected` to `head`, if it is still at `expected` and the Commit
   * was sealed with the Drive's generation.
   */
  moveHead(mover: Mover, { expected, head, generation }: MoveHeadRequest): MoveResult {
    const stored = this.#reachedBy(mover);
    if (stored === null) {
      return { outcome: "not_found" };
    }
    if (mover.kind === "agent" && this.#grant(mover.agentId)?.access !== "read_write") {
      return { outcome: "read_only" };
    }
    // Checked before the Head: a Commit sealed with an old key must be sealed again anyway.
    if (generation !== stored.generation) {
      return { outcome: "old_generation" };
    }
    if (!sameHead(stored.head, expected)) {
      return { outcome: "conflict", head: stored.head };
    }
    // From what is stored, so nothing the record leaves out is lost.
    this.ctx.storage.kv.put<Stored>(KEY, { ...(this.#stored() as Stored), head });
    this.#broadcast({ type: "head", head });
    return { outcome: "moved", head };
  }

  /**
   * Accepts a Live Sync socket and sends it the Head now. The Worker calls this only for a
   * WebSocket upgrade from a caller it has checked reaches the Drive, named in
   * {@link LIVE_CALLER_HEADER}; each socket is tagged with it.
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

  /** Answers `{ "type": "ask" }` with the Head now. Anything else is ignored. */
  override webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): void {
    if (typeof message !== "string" || !isAsk(message)) {
      return;
    }
    const drive = this.#drive();
    if (drive !== null) {
      ws.send(JSON.stringify(current(drive)));
    }
  }

  /** Completes the closing handshake a mount started. */
  override webSocketClose(ws: WebSocket, code: number, reason: string): void {
    // 1005 and 1006 say no code was sent; 1004 and 1015 can't be sent at all.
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
      } catch {
        // The socket is closing; its mount reads the Head again when it reconnects.
      }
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

  /** Every Agent's grant, by Agent ID. */
  #grants(): [Hex, Grant][] {
    return Array.from(this.ctx.storage.kv.list<Grant>({ prefix: AGENT_PREFIX }), ([key, grant]) => [
      key.slice(AGENT_PREFIX.length) as Hex,
      grant,
    ]);
  }

  /** `drive` with the Agents a new generation is to be sealed to, while it needs one. */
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

  /**
   * The Drive as its Members see it, or null if it doesn't exist or was made before
   * Workspaces.
   */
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

/** What is stored of a new `drive`. */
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

/**
 * The Drive as its Members see it, with no Agents listed, or null for a Drive made before
 * Workspaces.
 */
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
