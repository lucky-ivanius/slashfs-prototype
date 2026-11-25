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
 * read-write, and the Drive Key sealed to their public key for one Drive Key Generation. An
 * Agent reaches only the Drives it has a grant on, and only a read-write Agent moves the Head.
 *
 * Live Sync (SPEC §5.6): every mount of the Drive keeps a WebSocket here, accepted through
 * {@link DriveState.fetch} once the Worker has checked the caller reaches the Drive. Each
 * socket hears, in the order they happened:
 *
 * - `{ "type": "current", "head": <Head or null> }`: the Head now. Sent first on every
 *   socket, and again whenever the mount sends `{ "type": "ask" }`.
 * - `{ "type": "head", "head": <Head> }`: the Head moved, sent on every move.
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
type LiveMessage = { type: "current"; head: Head | null } | { type: "head"; head: Head };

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

/** The close code an Agent's Live Sync socket gets when the Agent is removed. */
export const REMOVED_CLOSE_CODE = 4001;

/** A Drive as the Members of its Workspace see it. */
export type DriveRecord = {
  workspaceId: string;
  driveId: Hex;
  /** The Drive Key Generation `wrappedKey` is for, from 1. */
  generation: number;
  wrappedKey: Hex;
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
  head: Head | null;
};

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
 * - `not_found`: the caller reaches no Drive with this ID.
 * - `read_only`: the caller is a read-only Agent, which never moves the Head.
 */
export type MoveResult =
  | { outcome: "moved"; head: Head }
  | { outcome: "conflict"; head: Head | null }
  | { outcome: "not_found" | "read_only" };

/** What is stored. A Drive made before Workspaces lacks the Workspace and generation. */
type Stored = Omit<DriveRecord, "workspaceId" | "generation"> &
  Partial<Pick<DriveRecord, "workspaceId" | "generation">>;

/** An Agent's grant, as stored. */
type Grant = Omit<AgentDriveGrant, "driveId">;

const KEY = "drive";
const AGENT_PREFIX = "agent:";

export class DriveState extends DurableObject<CloudflareBindings> {
  /** Creates the Drive in `workspaceId`, unless this ID is already in use. */
  create(workspaceId: string, driveId: Hex, generation: number, wrappedKey: Hex): CreateResult {
    const stored = this.#stored();
    if (stored === undefined) {
      const drive: DriveRecord = { workspaceId, driveId, generation, wrappedKey, head: null };
      this.ctx.storage.kv.put<Stored>(KEY, drive);
      return { outcome: "created", drive };
    }
    const yours = stored.workspaceId === workspaceId;
    const drive = record(stored);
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
    const { workspaceId, driveId, head } = drive;
    return { workspaceId, driveId, head, ...grant };
  }

  /** Lets the Agent `agentId` of `workspaceId` use the Drive, with its Drive Key sealed to it. */
  grantAgent(workspaceId: string, agentId: Hex, grant: AgentDriveGrant): GrantResult {
    const drive = this.#drive();
    if (drive === null || drive.workspaceId !== workspaceId) {
      return { outcome: "not_found" };
    }
    if (grant.generation !== drive.generation) {
      return { outcome: "old_generation" };
    }
    const { access, generation, sealedKey } = grant;
    this.ctx.storage.kv.put<Grant>(AGENT_PREFIX + agentId, { access, generation, sealedKey });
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

  /** Moves the Head from `expected` to `head`, if it is still at `expected`. */
  moveHead(mover: Mover, { expected, head }: MoveHeadRequest): MoveResult {
    const stored = this.#reachedBy(mover);
    if (stored === null) {
      return { outcome: "not_found" };
    }
    if (mover.kind === "agent" && this.#grant(mover.agentId)?.access !== "read_write") {
      return { outcome: "read_only" };
    }
    if (!sameHead(stored.head, expected)) {
      return { outcome: "conflict", head: stored.head };
    }
    this.ctx.storage.kv.put<Stored>(KEY, { ...stored, head });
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

  #reached(reachable: Reachable): DriveRecord | null {
    const drive = this.#drive();
    return drive !== null && reachable.includes(drive.workspaceId) ? drive : null;
  }

  /** The Drive as its Members see it, or null if it doesn't exist or was made before Workspaces. */
  #drive(): DriveRecord | null {
    const stored = this.#stored();
    return stored === undefined ? null : record(stored);
  }

  #stored(): Stored | undefined {
    return this.ctx.storage.kv.get<Stored>(KEY);
  }
}

function current(drive: DriveRecord): LiveMessage {
  return { type: "current", head: drive.head };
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

/** The Drive as its Members see it, or null for a Drive made before Workspaces. */
function record({
  workspaceId,
  driveId,
  generation,
  wrappedKey,
  head,
}: Stored): DriveRecord | null {
  if (workspaceId === undefined || generation === undefined) {
    return null;
  }
  return { workspaceId, driveId, generation, wrappedKey, head };
}
