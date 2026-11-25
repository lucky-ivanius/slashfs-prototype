/**
 * The Drives of the Workspaces an account can reach (SPEC §4.2): creating them, listing them,
 * and moving their Heads (SPEC §5.6). Each Drive's state lives in its own {@link DriveState},
 * which only acts for callers who reach the Drive's Workspace, and each Workspace lists its
 * Drives in its {@link WorkspaceState}.
 *
 * A Drive in a Workspace the caller can't reach answers exactly like a Drive that doesn't
 * exist, so nobody learns anything about Drives that aren't theirs.
 */

import type { Hex } from "viem";

import type { DriveRecord } from "../durable-objects/drive-state.ts";
import { LIVE_USER_HEADER } from "../durable-objects/drive-state.ts";
import { MAX_DRIVES_PER_WORKSPACE } from "../durable-objects/workspace-state.ts";
import type { CreateDriveRequest, Head, MoveHeadRequest } from "../lib/drive-request.ts";
import { CoordinatorError } from "../lib/errors.ts";
import { reachableWorkspaces } from "./membership.ts";
import { workspaceNotFound } from "./workspaces.ts";

/** What creating a Drive did: `created` is false when a retry found it already made. */
export type Created = { created: boolean; drive: DriveRecord };

/**
 * Creates a Drive in one of the Workspaces `userId` reaches. A retry with the same body
 * changes nothing.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` if `userId` reaches no such Workspace
 *   or it isn't set up; 409 `old_generation` if the Drive Key was wrapped for another
 *   generation than the Workspace's; 403 `too_many_drives` if the Workspace is full; 409
 *   `drive_exists` if the ID is in use.
 */
export async function createDrive(
  env: CloudflareBindings,
  userId: string,
  request: CreateDriveRequest,
): Promise<Created> {
  const { workspaceId, driveId, generation, wrappedKey } = request;
  if (!reachableWorkspaces(userId).includes(workspaceId)) {
    throw workspaceNotFound(workspaceId);
  }
  // List the Drive first, so a Drive never exists that its Members can't find. If creating
  // it fails below, the stray ID is skipped when listing.
  const workspace = env.WORKSPACE_STATE.getByName(workspaceId);
  const added = await workspace.addDrive(driveId, generation);
  switch (added.outcome) {
    case "added":
      break;
    case "not_found":
      throw workspaceNotFound(workspaceId);
    case "old_generation":
      throw new CoordinatorError(
        409,
        "old_generation",
        "the Drive Key was wrapped for another Drive Key Generation than the Workspace's; " +
          "nothing was changed",
      );
    case "full":
      throw new CoordinatorError(
        403,
        "too_many_drives",
        `the Workspace already has ${MAX_DRIVES_PER_WORKSPACE} Drives, the most one may have`,
      );
    default: {
      const _exhaustive: never = added.outcome;
      return _exhaustive;
    }
  }
  const result = await env.DRIVE_STATE.getByName(driveId).create(
    workspaceId,
    driveId,
    generation,
    wrappedKey,
  );
  if (result.outcome === "taken") {
    if (!result.yours) {
      // Listed above for nothing: the Drive is another Workspace's.
      await workspace.removeDrive(driveId);
    }
    throw new CoordinatorError(409, "drive_exists", `a Drive with ID ${driveId} exists`);
  }
  return { created: result.outcome === "created", drive: result.drive };
}

/** Every Drive in the Workspaces `userId` reaches, by Workspace, then in Drive ID order. */
export async function listDrives(env: CloudflareBindings, userId: string): Promise<DriveRecord[]> {
  const reachable = reachableWorkspaces(userId);
  const ids = await Promise.all(reachable.map((id) => env.WORKSPACE_STATE.getByName(id).drives()));
  const drives = await Promise.all(
    ids.flat().map((id) => env.DRIVE_STATE.getByName(id).get(reachable)),
  );
  return drives.filter((drive) => drive !== null);
}

/**
 * The Drive `driveId`, if `userId` reaches its Workspace.
 *
 * @throws {CoordinatorError} 404 if it doesn't exist or is in a Workspace `userId` doesn't
 *   reach.
 */
export async function getDrive(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
): Promise<DriveRecord> {
  const drive = await env.DRIVE_STATE.getByName(driveId).get(reachableWorkspaces(userId));
  if (drive === null) {
    throw driveNotFound(driveId);
  }
  return drive;
}

/**
 * Moves the Head of `driveId` by compare-and-swap. Several writers may Commit to one Drive;
 * one whose swap loses merges and tries again (ADR-0014).
 *
 * @throws {CoordinatorError} 404 if `userId` reaches no such Drive; 409 `head_moved`, with
 *   the current Head, if the Head is no longer the one the request expected.
 */
export async function moveHead(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
  request: MoveHeadRequest,
): Promise<Head> {
  const result = await env.DRIVE_STATE.getByName(driveId).moveHead(
    reachableWorkspaces(userId),
    request,
  );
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
    case "not_found":
      throw driveNotFound(driveId);
    default: {
      const _exhaustive: never = result;
      return _exhaustive;
    }
  }
}

/**
 * Hands a Live Sync WebSocket upgrade to the Drive's {@link DriveState}, which pushes each
 * Head move to it (SPEC §5.6).
 *
 * @throws {CoordinatorError} 426 `upgrade_required` if `request` is not a WebSocket upgrade;
 *   404 if `userId` reaches no such Drive.
 */
export async function openLiveSync(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
  request: Request,
): Promise<Response> {
  if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
    throw new CoordinatorError(
      426,
      "upgrade_required",
      "Live Sync is a WebSocket; send `Upgrade: websocket`",
    );
  }
  // Checked first, so nobody learns anything about a Drive that isn't theirs.
  await getDrive(env, userId, driveId);
  const forwarded = new Request(request);
  forwarded.headers.set(LIVE_USER_HEADER, userId);
  return env.DRIVE_STATE.getByName(driveId).fetch(forwarded);
}

function driveNotFound(driveId: Hex): CoordinatorError {
  return new CoordinatorError(
    404,
    "drive_not_found",
    `your account has no Drive with ID ${driveId}`,
  );
}
