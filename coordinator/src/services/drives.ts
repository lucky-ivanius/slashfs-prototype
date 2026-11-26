/**
 * The Drives of the Workspaces an account can reach (SPEC §4.2): creating them, listing them,
 * and moving their Heads (SPEC §5.6). Each Drive's state lives in its own {@link DriveState},
 * which only acts for callers who reach the Drive's Workspace, and each Workspace lists its
 * Drives in its {@link WorkspaceState}.
 *
 * An Agent reaches only the Drives it was made for, sees each with its Drive Key sealed to it,
 * and moves the Head only if it is read-write (ADR-0018).
 *
 * Once someone loses access to a Drive, a Member's app makes its next Drive Key Generation
 * with {@link addGeneration}, and Head moves sealed with an older one are refused (ADR-0017).
 *
 * A Drive in a Workspace the caller can't reach answers exactly like a Drive that doesn't
 * exist, so nobody learns anything about Drives that aren't theirs.
 */

import type { Hex } from "viem";

import type {
  AddGenerationResult,
  AgentDriveRecord,
  DriveRecord,
  MoveResult,
  Mover,
  NewGeneration,
  Reachable,
} from "../durable-objects/drive-state.ts";
import { LIVE_CALLER_HEADER, agentTag } from "../durable-objects/drive-state.ts";
import { MAX_DRIVES_PER_WORKSPACE } from "../durable-objects/workspace-state.ts";
import type { CreateDriveRequest, Head, MoveHeadRequest } from "../lib/drive-request.ts";
import { CoordinatorError } from "../lib/errors.ts";
import type { Caller } from "../types.ts";
import {
  membershipOf,
  personalWorkspaceId,
  reachableWorkspaces,
  workspaceNotFound,
} from "./membership.ts";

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
  // The personal Workspace needs no word from Clerk.
  if ((await membershipOf(env, userId, workspaceId)) === null) {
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
      const _exhaustive: never = added;
      return _exhaustive;
    }
  }
  const state = env.DRIVE_STATE.getByName(driveId);
  const result = await state.create(workspaceId, driveId, generation, wrappedKey);
  if (result.outcome === "taken") {
    if (!result.yours) {
      // Listed above for nothing: the Drive is another Workspace's.
      await workspace.removeDrive(driveId);
    }
    throw new CoordinatorError(409, "drive_exists", `a Drive with ID ${driveId} exists`);
  }
  if (added.outcome === "added" && added.nextGeneration !== null) {
    // A removed Member still has the Workspace Key this Drive's key is wrapped under, so it
    // needs a new one too, once the Workspace has its next Workspace Key (ADR-0017).
    await state.requireWorkspaceGeneration(added.nextGeneration);
    const drive = await state.get([workspaceId]);
    if (drive !== null) {
      return { created: result.outcome === "created", drive };
    }
  }
  return { created: result.outcome === "created", drive: result.drive };
}

/** A Drive as the caller sees it: wrapped for a Member, sealed for an Agent. */
export type CallerDrive = DriveRecord | AgentDriveRecord;

/**
 * Every Drive the caller reaches: for a Member, those of their Workspaces, by Workspace, then
 * in Drive ID order; for an Agent, the ones it was made for, in the order it was given them.
 */
export async function listDrives(env: CloudflareBindings, caller: Caller): Promise<CallerDrive[]> {
  if (caller.kind === "agent") {
    const drives = await Promise.all(
      caller.drives.map(({ driveId }) =>
        env.DRIVE_STATE.getByName(driveId).getForAgent(caller.agentId),
      ),
    );
    return drives.filter((drive) => drive !== null);
  }
  const reachable = await reachableWorkspaces(env, caller.userId);
  const ids = await Promise.all(reachable.map((id) => env.WORKSPACE_STATE.getByName(id).drives()));
  const drives = await Promise.all(
    ids.flat().map((id) => env.DRIVE_STATE.getByName(id).get(reachable)),
  );
  return drives.filter((drive) => drive !== null);
}

/**
 * The Drive `driveId`, if the caller reaches it.
 *
 * @throws {CoordinatorError} 404 if it doesn't exist or the caller doesn't reach it.
 */
export async function getDrive(
  env: CloudflareBindings,
  caller: Caller,
  driveId: Hex,
): Promise<CallerDrive> {
  const state = env.DRIVE_STATE.getByName(driveId);
  const drive =
    caller.kind === "agent"
      ? await state.getForAgent(caller.agentId)
      : await reaching<DriveRecord | null>(
          env,
          caller.userId,
          async (reachable) => state.get(reachable),
          (found) => found !== null,
        );
  if (drive === null) {
    throw driveNotFound(driveId);
  }
  return drive;
}

/**
 * Moves the Head of `driveId` by compare-and-swap. Several writers may Commit to one Drive;
 * one whose swap loses merges and tries again (ADR-0014).
 *
 * @throws {CoordinatorError} 404 if the caller reaches no such Drive; 403 `read_only` if the
 *   caller is a read-only Agent; 409 `old_generation` if the Commit was sealed with another
 *   Drive Key Generation than the Drive's; 409 `head_moved`, with the current Head, if the
 *   Head is no longer the one the request expected.
 */
export async function moveHead(
  env: CloudflareBindings,
  caller: Caller,
  driveId: Hex,
  request: MoveHeadRequest,
): Promise<Head> {
  const state = env.DRIVE_STATE.getByName(driveId);
  const result =
    caller.kind === "agent"
      ? await state.moveHead({ kind: "agent", agentId: caller.agentId }, request)
      : await reaching<MoveResult>(
          env,
          caller.userId,
          async (reachable) =>
            state.moveHead({ kind: "member", reachable } satisfies Mover, request),
          (moved) => moved.outcome !== "not_found",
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
    case "read_only":
      throw readOnly();
    case "old_generation":
      throw new CoordinatorError(
        409,
        "old_generation",
        "the Drive has a newer Drive Key Generation than this Commit was sealed with; seal it " +
          "again with the newest; nothing was changed",
      );
    default: {
      const _exhaustive: never = result;
      return _exhaustive;
    }
  }
}

/**
 * Stores the next Drive Key Generation of `driveId` that the Member `userId` made, if the
 * Drive still needs it (ADR-0017). Every mount of the Drive hears of it through Live Sync.
 * It must be wrapped under the Workspace's newest Workspace Key, and not while the Workspace
 * needs a new one, which a removed Member would not get.
 *
 * @throws {CoordinatorError} 404 if `userId` reaches no such Drive; 409 `old_generation` if
 *   the Drive is not at the generation before it, or needs none, as when another app made
 *   it first, or if it is wrapped under a Workspace Key that is not the Workspace's newest;
 *   409 `agents_changed` if it isn't sealed to exactly the Drive's Agents. Nothing changes
 *   then.
 */
export async function addGeneration(
  env: CloudflareBindings,
  userId: string,
  driveId: Hex,
  next: NewGeneration,
): Promise<DriveRecord> {
  const state = env.DRIVE_STATE.getByName(driveId);
  const drive = await reaching<DriveRecord | null>(
    env,
    userId,
    async (reachable) => state.get(reachable),
    (found) => found !== null,
  );
  if (drive === null) {
    throw driveNotFound(driveId);
  }
  const workspace = await env.WORKSPACE_STATE.getByName(drive.workspaceId).get();
  const needed = workspace !== null && !workspace.personal && workspace.needsGeneration === true;
  if (workspace === null || needed || next.workspaceGeneration !== workspace.generation) {
    throw oldWorkspaceKey();
  }
  const result = await reaching<AddGenerationResult>(
    env,
    userId,
    async (reachable) => state.addGeneration(reachable, next),
    (added) => added.outcome !== "not_found",
  );
  switch (result.outcome) {
    case "added":
      return result.drive;
    case "not_found":
      throw driveNotFound(driveId);
    case "old_generation":
      throw new CoordinatorError(
        409,
        "old_generation",
        "the Drive is not waiting for this Drive Key Generation; another app may have made " +
          "it first, so read the Drive again; nothing was changed",
      );
    case "agents_changed":
      throw new CoordinatorError(
        409,
        "agents_changed",
        "the new Drive Key Generation must be sealed to exactly the Drive's Agents; read the " +
          "Drive again; nothing was changed",
      );
    case "old_workspace_key":
      throw oldWorkspaceKey();
    default: {
      const _exhaustive: never = result;
      return _exhaustive;
    }
  }
}

/** The refusal for a Drive Key wrapped under a Workspace Key that is not the newest. */
function oldWorkspaceKey(): CoordinatorError {
  return new CoordinatorError(
    409,
    "old_generation",
    "the new Drive Key must be wrapped under the Workspace's newest Workspace Key, made once " +
      "it needs no new one; read the Workspace again; nothing was changed",
  );
}

/**
 * Hands a Live Sync WebSocket upgrade to the Drive's {@link DriveState}, which pushes each
 * Head move to it (SPEC §5.6).
 *
 * @throws {CoordinatorError} 426 `upgrade_required` if `request` is not a WebSocket upgrade;
 *   404 if the caller reaches no such Drive.
 */
export async function openLiveSync(
  env: CloudflareBindings,
  caller: Caller,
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
  await getDrive(env, caller, driveId);
  const forwarded = new Request(request);
  forwarded.headers.set(
    LIVE_CALLER_HEADER,
    caller.kind === "agent" ? agentTag(caller.agentId) : caller.userId,
  );
  return env.DRIVE_STATE.getByName(driveId).fetch(forwarded);
}

/**
 * Runs `act` on one Drive for the Member `userId`, reaching first only their personal
 * Workspace, which needs no word from Clerk, and then, if that `found` no Drive, every
 * Workspace they reach. So a personal Drive keeps working while Clerk is down (SPEC §4.2).
 * A Drive's Durable Object changes nothing for a caller who doesn't reach it, so the first
 * try is safe for a shared Drive.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if the Drive isn't personal and Clerk must
 *   be asked and can't be.
 */
async function reaching<T>(
  env: CloudflareBindings,
  userId: string,
  act: (reachable: Reachable) => Promise<T>,
  found: (result: T) => boolean,
): Promise<T> {
  const personal = await act([personalWorkspaceId(userId)]);
  if (found(personal)) {
    return personal;
  }
  return act(await reachableWorkspaces(env, userId));
}

/** The refusal for a read-only Agent that tries to change a Drive. */
export function readOnly(): CoordinatorError {
  return new CoordinatorError(
    403,
    "read_only",
    "this Agent may only read this Drive; nothing was changed",
  );
}

function driveNotFound(driveId: Hex): CoordinatorError {
  return new CoordinatorError(
    404,
    "drive_not_found",
    `your account has no Drive with ID ${driveId}`,
  );
}
