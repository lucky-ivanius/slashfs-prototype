/**
 * One Drive's state (SPEC §4.2, ADR-0003): who owns it, its Drive Key wrapped under the
 * owner's Master Key, and its Head. One instance per Drive ID.
 *
 * The Relayer never sees plaintext: the wrapped key is sealed on the owner's Mac, and the
 * Head is only a location on 0G. Every method takes the caller's Clerk user ID and acts only
 * for the owner, so no route can hand one user's Drive to another.
 *
 * The Head moves only by compare-and-swap. Each method reads and writes storage with no
 * `await` in between, so two calls can't interleave and a stale Head can't win.
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

import { type Head, sameHead } from "../lib/drive-request.ts";

/** A Drive as its owner sees it. */
export type DriveRecord = { driveId: Hex; wrappedKey: Hex; head: Head | null };

/**
 * - `created`: the Drive is new.
 * - `exists`: the caller already created this Drive with this key, so a retry changes
 *   nothing.
 * - `taken`: the ID belongs to another account's Drive, or to one of the caller's own
 *   Drives with another key (`yours`). Nothing changes either way.
 */
export type CreateResult =
  | { outcome: "created" | "exists"; drive: DriveRecord }
  | { outcome: "taken"; yours: boolean };

/**
 * - `moved`: the Head was `expected` and is now the new Head.
 * - `conflict`: the Head had moved on; it is `head`, and nothing changed.
 * - `not_found`: the caller owns no Drive with this ID.
 */
export type MoveResult =
  | { outcome: "moved"; head: Head }
  | { outcome: "conflict"; head: Head | null }
  | { outcome: "not_found" };

type Stored = DriveRecord & { owner: string };

const KEY = "drive";

export class DriveState extends DurableObject<CloudflareBindings> {
  /** Creates the Drive for `owner`, unless this ID is already in use. */
  create(owner: string, driveId: Hex, wrappedKey: Hex): CreateResult {
    const stored = this.#stored();
    if (stored === undefined) {
      const drive: DriveRecord = { driveId, wrappedKey, head: null };
      this.ctx.storage.kv.put<Stored>(KEY, { ...drive, owner });
      return { outcome: "created", drive };
    }
    const yours = stored.owner === owner;
    if (yours && stored.wrappedKey === wrappedKey) {
      return { outcome: "exists", drive: record(stored) };
    }
    return { outcome: "taken", yours };
  }

  /** The Drive, if `owner` owns it. */
  get(owner: string): DriveRecord | null {
    const stored = this.#owned(owner);
    return stored === undefined ? null : record(stored);
  }

  /** Moves the Head from `expected` to `head`, if it is still at `expected`. */
  moveHead(owner: string, expected: Head | null, head: Head): MoveResult {
    const stored = this.#owned(owner);
    if (stored === undefined) {
      return { outcome: "not_found" };
    }
    if (!sameHead(stored.head, expected)) {
      return { outcome: "conflict", head: stored.head };
    }
    this.ctx.storage.kv.put<Stored>(KEY, { ...stored, head });
    return { outcome: "moved", head };
  }

  #owned(owner: string): Stored | undefined {
    const stored = this.#stored();
    return stored?.owner === owner ? stored : undefined;
  }

  #stored(): Stored | undefined {
    return this.ctx.storage.kv.get<Stored>(KEY);
  }
}

function record({ driveId, wrappedKey, head }: Stored): DriveRecord {
  return { driveId, wrappedKey, head };
}
