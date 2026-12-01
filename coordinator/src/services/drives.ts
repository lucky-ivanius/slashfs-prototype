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

export type Created = { created: boolean; drive: DriveRecord };

export async function createDrive(
  env: CloudflareBindings,
  userId: string,
  request: CreateDriveRequest,
): Promise<Created> {
  const { workspaceId, driveId, generation, wrappedKey } = request;
  if ((await membershipOf(env, userId, workspaceId)) === null) {
    throw workspaceNotFound(workspaceId);
  }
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
      await workspace.removeDrive(driveId);
    }
    throw new CoordinatorError(409, "drive_exists", `a Drive with ID ${driveId} exists`);
  }
  if (added.outcome === "added" && added.nextGeneration !== null) {
    await state.requireWorkspaceGeneration(added.nextGeneration);
    const drive = await state.get([workspaceId]);
    if (drive !== null) {
      return { created: result.outcome === "created", drive };
    }
  }
  return { created: result.outcome === "created", drive: result.drive };
}

export type CallerDrive = DriveRecord | AgentDriveRecord;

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
 * Moves the Head by compare-and-swap. A writer whose swap loses gets 409 `head_moved` with the
 * current Head, and merges and tries again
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
 * Refused unless wrapped under the Workspace's newest Workspace Key, so a removed Member can't
 * open it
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

function oldWorkspaceKey(): CoordinatorError {
  return new CoordinatorError(
    409,
    "old_generation",
    "the new Drive Key must be wrapped under the Workspace's newest Workspace Key, made once " +
      "it needs no new one; read the Workspace again; nothing was changed",
  );
}

/** Checks the caller reaches the Drive before handing the WebSocket upgrade to its `DriveState` */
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
  await getDrive(env, caller, driveId);
  const forwarded = new Request(request);
  forwarded.headers.set(
    LIVE_CALLER_HEADER,
    caller.kind === "agent" ? agentTag(caller.agentId) : caller.userId,
  );
  return env.DRIVE_STATE.getByName(driveId).fetch(forwarded);
}

/**
 * Tries the caller's personal Workspace first, which needs no Clerk call, so a personal Drive
 * keeps working while Clerk is down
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
