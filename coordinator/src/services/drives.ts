/**
 * A user's Drives (SPEC §4.2): creating them, listing them, moving their Heads, and their
 * Writer Leases (SPEC §5.6). Each Drive's state lives in its own {@link DriveState}, which
 * only acts for the Drive's owner.
 *
 * A Drive another user owns answers exactly like a Drive that doesn't exist, so nobody
 * learns anything about Drives that aren't theirs.
 */

import type { Hex } from "viem";

import type { DriveRecord, LeaseClaim, ReleaseResult } from "../durable-objects/drive-state.ts";
import { MAX_DRIVES_PER_USER } from "../durable-objects/user-drives.ts";
import type {
  ClaimLeaseRequest,
  CreateDriveRequest,
  Head,
  LeaseHolder,
  MoveHeadRequest,
} from "../lib/drive-request.ts";
import { CoordinatorError } from "../lib/errors.ts";

/** What creating a Drive did: `created` is false when a retry found it already made. */
export type Created = { created: boolean; drive: DriveRecord };

/** Creates a Drive owned by `userId`. A retry with the same body changes nothing. */
export async function createDrive(
  env: CloudflareBindings,
  userId: string,
  request: CreateDriveRequest,
): Promise<Created> {
  // List the Drive first, so a Drive never exists that its owner can't find. If creating
  // it fails below, the stray ID is skipped when listing.
  const drives = env.USER_DRIVES.getByName(userId);
  if (!(await drives.add(request.driveId))) {
    throw new CoordinatorError(
      403,
      "too_many_drives",
      `you already have ${MAX_DRIVES_PER_USER} Drives, the most one account may have`,
    );
  }
  const result = await env.DRIVE_STATE.getByName(request.driveId).create(
    userId,
    request.driveId,
    request.wrappedKey,
  );
  if (result.outcome === "taken") {
    if (!result.yours) {
      // Listed above for nothing: the Drive is someone else's.
      await drives.remove(request.driveId);
    }
    throw new CoordinatorError(409, "drive_exists", `a Drive with ID ${request.driveId} exists`);
  }
  return { created: result.outcome === "created", drive: result.drive };
}

/** Every Drive `userId` owns, in Drive ID order. */
export async function listDrives(env: CloudflareBindings, userId: string): Promise<DriveRecord[]> {
  const ids = await env.USER_DRIVES.getByName(userId).list();
  const drives = await Promise.all(ids.map((id) => env.DRIVE_STATE.getByName(id).get(userId)));
  return drives.filter((drive) => drive !== null);
}

/**
 * The Drive `driveId`, if `userId` owns it.
 *
 * @throws {CoordinatorError} 404 if it doesn't exist or another user owns it.
 */
export async function getDrive(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
): Promise<DriveRecord> {
  const drive = await env.DRIVE_STATE.getByName(driveId).get(userId);
  if (drive === null) {
    throw driveNotFound(driveId);
  }
  return drive;
}

/**
 * Moves the Head of `driveId` by compare-and-swap, for the device holding its Writer Lease.
 *
 * @throws {CoordinatorError} 404 if `userId` owns no such Drive; 409 `not_lease_holder` if the
 *   request's holder does not hold the Writer Lease; 409 `head_moved`, with the current
 *   Head, if the Head is no longer the one the request expected.
 */
export async function moveHead(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
  request: MoveHeadRequest,
): Promise<Head> {
  const result = await env.DRIVE_STATE.getByName(driveId).moveHead(userId, request);
  switch (result.outcome) {
    case "moved":
      return result.head;
    case "conflict":
      throw new CoordinatorError(
        409,
        "head_moved",
        "the Drive's Head moved since this Commit started; nothing was changed",
        { head: result.head },
      );
    case "not_holder":
      throw new CoordinatorError(
        409,
        "not_lease_holder",
        "this device does not hold the Drive's Writer Lease, so it can't move the Head; " +
          "nothing was changed",
      );
    case "not_found":
      throw driveNotFound(driveId);
    default: {
      const _exhaustive: never = result;
      return _exhaustive;
    }
  }
}

/** The answer to a Writer Lease claim, as the client sees it. */
export type LeaseAnswer = {
  status: Exclude<LeaseClaim["outcome"], "not_found">;
  /** Whether another device asked the caller, who holds the lease, to hand it over. */
  handOver: boolean;
  /** How long the current holder's lease has left. */
  expiresInMs: number;
  /** The Head as of the claim. */
  head: Head | null;
};

/**
 * Claims or renews the Writer Lease of `driveId`, or asks for a take-over.
 *
 * @throws {CoordinatorError} 404 if `userId` owns no such Drive.
 */
export async function claimLease(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
  request: ClaimLeaseRequest,
): Promise<LeaseAnswer> {
  const claim = await env.DRIVE_STATE.getByName(driveId).claimLease(userId, request);
  if (claim.outcome === "not_found") {
    throw driveNotFound(driveId);
  }
  return {
    status: claim.outcome,
    handOver: claim.outcome === "held" && claim.handOver,
    expiresInMs: claim.expiresInMs,
    head: claim.head,
  };
}

/**
 * Lets go of the Writer Lease of `driveId`, if `holder` holds it.
 *
 * @throws {CoordinatorError} 404 if `userId` owns no such Drive.
 */
export async function releaseLease(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
  holder: LeaseHolder,
): Promise<Exclude<ReleaseResult["outcome"], "not_found">> {
  const { outcome } = await env.DRIVE_STATE.getByName(driveId).releaseLease(userId, holder);
  if (outcome === "not_found") {
    throw driveNotFound(driveId);
  }
  return outcome;
}

function driveNotFound(driveId: Hex): CoordinatorError {
  return new CoordinatorError(
    404,
    "drive_not_found",
    `your account has no Drive with ID ${driveId}`,
  );
}
