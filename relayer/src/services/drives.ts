/**
 * A user's Drives (SPEC §4.2): creating them, listing them, and moving their Heads. Each
 * Drive's state lives in its own {@link DriveState}, which only acts for the Drive's owner.
 *
 * A Drive another user owns answers exactly like a Drive that doesn't exist, so nobody
 * learns anything about Drives that aren't theirs.
 */

import type { Hex } from "viem";

import type { DriveRecord } from "../durable-objects/drive-state.ts";
import { MAX_DRIVES_PER_USER } from "../durable-objects/user-drives.ts";
import type { CreateDriveRequest, Head, MoveHeadRequest } from "../lib/drive-request.ts";
import { RelayerError } from "../lib/errors.ts";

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
    throw new RelayerError(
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
    throw new RelayerError(409, "drive_exists", `a Drive with ID ${request.driveId} exists`);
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
 * @throws {RelayerError} 404 if it doesn't exist or another user owns it.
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
 * Moves the Head of `driveId` by compare-and-swap.
 *
 * @throws {RelayerError} 404 if `userId` owns no such Drive; 409 `head_moved`, with the
 *   current Head, if the Head is no longer the one the request expected.
 */
export async function moveHead(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
  request: MoveHeadRequest,
): Promise<Head> {
  const result = await env.DRIVE_STATE.getByName(driveId).moveHead(
    userId,
    request.expected,
    request.head,
  );
  switch (result.outcome) {
    case "moved":
      return result.head;
    case "conflict":
      throw new RelayerError(
        409,
        "head_moved",
        "the Drive's Head moved since this Commit started; nothing was changed",
        { head: result.head },
      );
    case "not_found":
      throw driveNotFound(driveId);
  }
}

function driveNotFound(driveId: Hex): RelayerError {
  return new RelayerError(404, "drive_not_found", `your account has no Drive with ID ${driveId}`);
}
