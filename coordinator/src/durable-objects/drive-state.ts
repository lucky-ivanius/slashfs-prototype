/**
 * One Drive's state (SPEC §4.2, ADR-0003): the Workspace it belongs to, its Drive Key wrapped
 * under the Workspace Key for one Drive Key Generation, its Head, and its Writer Lease
 * (SPEC §5.6). One instance per Drive ID.
 *
 * The Coordinator never sees plaintext: the wrapped key is sealed on a Member's Mac, and the
 * Head is only a location on 0G. Every method takes the Workspaces the caller can reach and
 * acts only if the Drive's is one of them, so no route can hand one Workspace's Drive to
 * someone outside it. A Drive made before Workspaces has none, and nobody reaches it.
 *
 * The Head moves only by compare-and-swap, and only for the device that holds the Writer
 * Lease. Each method reads and writes storage with no `await` in between, so two calls can't
 * interleave and a stale Head can't win.
 *
 * The Writer Lease: a device (one mount, named by a random holder ID it makes for itself)
 * claims the lease and renews it by claiming it again. A lease not renewed for
 * {@link LEASE_TTL_MS} has expired, and the next device to claim it gets it. Until then it
 * stays its holder's, so a holder that was offline for a while can still Commit if nobody
 * took it. A take-over is a request the holder sees when it next renews: it Commits what is
 * Pending and releases the lease, which then goes straight to the device that asked. The
 * request lapses if that device stops asking for {@link TAKE_OVER_TTL_MS}, and so does a
 * lease handed to it that it never claims.
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

import {
  type ClaimLeaseRequest,
  type Head,
  type LeaseHolder,
  type MoveHeadRequest,
  sameHead,
} from "../lib/drive-request.ts";

/** How long a Writer Lease lasts without renewal: 2 minutes (SPEC §6). */
export const LEASE_TTL_MS = 120_000;

/**
 * How long a take-over request lasts unless the device waiting asks again. It asks every
 * 2 s, so this outlives a few lost calls, and a device that gave up stops blocking the Drive
 * soon after.
 */
export const TAKE_OVER_TTL_MS = 10_000;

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
 * - `not_holder`: the caller's device does not hold the Writer Lease, so nothing changed.
 * - `not_found`: the caller reaches no Drive with this ID.
 */
export type MoveResult =
  | { outcome: "moved"; head: Head }
  | { outcome: "conflict"; head: Head | null }
  | { outcome: "not_holder" }
  | { outcome: "not_found" };

/**
 * What claiming the Writer Lease found. Each carries the Head as of the claim, and how long
 * the current holder's lease has left.
 *
 * - `held`: the caller holds the lease now. `handOver` says another device asked to take
 *   it over: the caller should Commit what is Pending, then release it.
 * - `elsewhere`: another device holds it, and the caller did not ask to take it over.
 * - `waiting`: another device holds it, and has been asked to hand it over.
 * - `not_found`: the caller reaches no Drive with this ID.
 */
export type LeaseClaim =
  | { outcome: "held"; handOver: boolean; expiresInMs: number; head: Head | null }
  | { outcome: "elsewhere" | "waiting"; expiresInMs: number; head: Head | null }
  | { outcome: "not_found" };

/**
 * - `released`: the caller held the lease, and now nobody does.
 * - `handed_over`: the caller held it, and the device waiting to take it over holds it now.
 * - `not_held`: the caller did not hold it, so nothing changed.
 * - `not_found`: the caller reaches no Drive with this ID.
 */
export type ReleaseResult = { outcome: "released" | "handed_over" | "not_held" | "not_found" };

/** What is stored. A Drive made before Workspaces lacks the Workspace and generation. */
type Stored = Omit<DriveRecord, "workspaceId" | "generation"> &
  Partial<Pick<DriveRecord, "workspaceId" | "generation">>;

type StoredLease = {
  holder: LeaseHolder;
  /** When it expires, in milliseconds since the Unix epoch. */
  expiresAt: number;
  /** A device's request to take it over, and when that lapses. */
  takeOver: { by: LeaseHolder; expiresAt: number } | null;
};

const KEY = "drive";
const LEASE_KEY = "lease";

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

  /**
   * Moves the Head from `expected` to `head`, if it is still at `expected` and `holder`
   * holds the Writer Lease.
   */
  moveHead(reachable: Reachable, { holder, expected, head }: MoveHeadRequest): MoveResult {
    const stored = this.#reached(reachable);
    if (stored === null) {
      return { outcome: "not_found" };
    }
    if (this.#lease()?.holder !== holder) {
      return { outcome: "not_holder" };
    }
    if (!sameHead(stored.head, expected)) {
      return { outcome: "conflict", head: stored.head };
    }
    this.ctx.storage.kv.put<Stored>(KEY, { ...stored, head });
    return { outcome: "moved", head };
  }

  /**
   * Claims or renews the Writer Lease for `holder`, or with `takeOver` asks its holder to
   * hand it over. `now` is the time in milliseconds since the Unix epoch; the routes leave
   * it to the Durable Object's clock, and tests pass their own.
   */
  claimLease(
    reachable: Reachable,
    { holder, takeOver }: ClaimLeaseRequest,
    now: number = Date.now(),
  ): LeaseClaim {
    const stored = this.#reached(reachable);
    if (stored === null) {
      return { outcome: "not_found" };
    }
    const lease = this.#lease();
    if (lease === undefined || lease.holder === holder || lease.expiresAt <= now) {
      // A request still waiting stays with a holder that renews, and goes with one that
      // lost the lease.
      const request =
        lease?.holder === holder && lease.takeOver !== null && lease.takeOver.expiresAt > now
          ? lease.takeOver
          : null;
      this.#putLease({ holder, expiresAt: now + LEASE_TTL_MS, takeOver: request });
      return {
        outcome: "held",
        handOver: request !== null,
        expiresInMs: LEASE_TTL_MS,
        head: stored.head,
      };
    }
    if (takeOver) {
      this.#putLease({ ...lease, takeOver: { by: holder, expiresAt: now + TAKE_OVER_TTL_MS } });
    }
    return {
      outcome: takeOver ? "waiting" : "elsewhere",
      expiresInMs: lease.expiresAt - now,
      head: stored.head,
    };
  }

  /**
   * Lets go of the Writer Lease, if `holder` holds it. A device waiting to take it over
   * gets it at once.
   */
  releaseLease(reachable: Reachable, holder: LeaseHolder, now: number = Date.now()): ReleaseResult {
    if (this.#reached(reachable) === null) {
      return { outcome: "not_found" };
    }
    const lease = this.#lease();
    if (lease?.holder !== holder) {
      return { outcome: "not_held" };
    }
    const request = lease.takeOver;
    if (request !== null && request.expiresAt > now) {
      // Only as long as the request had left: the device that asked gets the full lease
      // when it next claims, and one that has gone frees the Drive as soon.
      this.#putLease({ holder: request.by, expiresAt: request.expiresAt, takeOver: null });
      return { outcome: "handed_over" };
    }
    this.ctx.storage.kv.delete(LEASE_KEY);
    return { outcome: "released" };
  }

  #reached(reachable: Reachable): DriveRecord | null {
    const stored = this.#stored();
    const drive = stored === undefined ? null : record(stored);
    return drive !== null && reachable.includes(drive.workspaceId) ? drive : null;
  }

  #stored(): Stored | undefined {
    return this.ctx.storage.kv.get<Stored>(KEY);
  }

  #lease(): StoredLease | undefined {
    return this.ctx.storage.kv.get<StoredLease>(LEASE_KEY);
  }

  #putLease(lease: StoredLease): void {
    this.ctx.storage.kv.put<StoredLease>(LEASE_KEY, lease);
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
