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
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

import { type Head, type MoveHeadRequest, sameHead } from "../lib/drive-request.ts";

/** A Drive as the Members of its Workspace see it. */
export type DriveRecord = {
  workspaceId: string;
  driveId: Hex;
  /** The Drive Key Generation `wrappedKey` is for, from 1. */
  generation: number;
  wrappedKey: Hex;
  head: Head | null;
};

/** Which Workspaces a caller can reach, by ID. */
export type Reachable = readonly string[];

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
 */
export type MoveResult =
  | { outcome: "moved"; head: Head }
  | { outcome: "conflict"; head: Head | null }
  | { outcome: "not_found" };

/** What is stored. A Drive made before Workspaces lacks the Workspace and generation. */
type Stored = Omit<DriveRecord, "workspaceId" | "generation"> &
  Partial<Pick<DriveRecord, "workspaceId" | "generation">>;

const KEY = "drive";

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

  /** Moves the Head from `expected` to `head`, if it is still at `expected`. */
  moveHead(reachable: Reachable, { expected, head }: MoveHeadRequest): MoveResult {
    const stored = this.#reached(reachable);
    if (stored === null) {
      return { outcome: "not_found" };
    }
    if (!sameHead(stored.head, expected)) {
      return { outcome: "conflict", head: stored.head };
    }
    this.ctx.storage.kv.put<Stored>(KEY, { ...stored, head });
    return { outcome: "moved", head };
  }

  #reached(reachable: Reachable): DriveRecord | null {
    const stored = this.#stored();
    const drive = stored === undefined ? null : record(stored);
    return drive !== null && reachable.includes(drive.workspaceId) ? drive : null;
  }

  #stored(): Stored | undefined {
    return this.ctx.storage.kv.get<Stored>(KEY);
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
