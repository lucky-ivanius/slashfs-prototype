import type { Hex } from "viem";

import type {
  NewWorkspaceGeneration,
  WorkspaceRecord,
} from "../durable-objects/workspace-state.ts";
import { createOrganization } from "../lib/clerk.ts";
import { CoordinatorError } from "../lib/errors.ts";
import {
  forgetMemberships,
  type Membership,
  membershipOf,
  memberships,
  personalWorkspaceId,
  requireAdmin,
  requireSharedAdmin,
  workspaceNotFound,
} from "./membership.ts";

export type CreatedWorkspace = { created: boolean; workspace: ListedWorkspace };

export type ListedWorkspace = WorkspaceRecord &
  Pick<Membership, "name" | "admin"> & { members?: MemberToSeal[]; newMembers?: MemberToSeal[] };

export type MemberToSeal = { userId: string; publicKey: Hex };

export type WorkspaceList = { workspaces: ListedWorkspace[]; canCreateWorkspaces: boolean };

/** A retry with the same key changes nothing */
export async function createPersonalWorkspace(
  env: CloudflareBindings,
  userId: string,
  wrappedKey: Hex,
): Promise<CreatedWorkspace> {
  const workspaceId = personalWorkspaceId(userId);
  const result = await env.WORKSPACE_STATE.getByName(workspaceId).createPersonal(
    workspaceId,
    wrappedKey,
  );
  if (result.outcome === "taken") {
    throw new CoordinatorError(
      409,
      "workspace_exists",
      "your personal Workspace was set up with another key; nothing was changed",
    );
  }
  return {
    created: result.outcome === "created",
    workspace: { ...result.workspace, name: null, admin: true },
  };
}

/** Makes the Clerk Organization only. The Workspace is set up later, by `setUpSharedWorkspace` */
export async function createSharedWorkspace(
  env: CloudflareBindings,
  userId: string,
  name: string,
): Promise<{ workspaceId: string; name: string }> {
  const { canCreateWorkspaces } = await memberships(env, userId);
  if (!canCreateWorkspaces) {
    throw new CoordinatorError(
      403,
      "workspaces_off",
      "shared Workspaces are not open yet; nothing was made",
    );
  }
  const workspaceId = await createOrganization(env, { name, createdBy: userId });
  await forgetMemberships(env, userId);
  return { workspaceId, name };
}

export async function setUpSharedWorkspace(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  sealedKey: Hex,
): Promise<CreatedWorkspace> {
  const membership = await requireAdmin(env, userId, workspaceId);
  if (membership.personal) {
    throw workspaceNotFound(workspaceId);
  }
  const result = await env.WORKSPACE_STATE.getByName(workspaceId).createShared(
    workspaceId,
    userId,
    sealedKey,
  );
  if (result.outcome === "taken") {
    throw new CoordinatorError(
      409,
      "workspace_exists",
      "this Workspace was set up already with another key; nothing was changed",
    );
  }
  return {
    created: result.outcome === "created",
    workspace: { ...result.workspace, name: membership.name, admin: membership.admin },
  };
}

export async function listWorkspaces(
  env: CloudflareBindings,
  userId: string,
): Promise<WorkspaceList> {
  const { workspaces, canCreateWorkspaces } = await memberships(env, userId);
  const listed = await Promise.all(
    workspaces.map((membership) => listedWorkspace(env, userId, membership)),
  );
  return { workspaces: listed.filter((w) => w !== null), canCreateWorkspaces };
}

export async function addWorkspaceGeneration(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  next: NewWorkspaceGeneration,
): Promise<ListedWorkspace> {
  const membership = await membershipOf(env, userId, workspaceId);
  if (membership === null || membership.personal) {
    throw workspaceNotFound(workspaceId);
  }
  const state = env.WORKSPACE_STATE.getByName(workspaceId);
  const added = await state.addGeneration(next, await sealedMembers(env, workspaceId));
  switch (added.outcome) {
    case "added":
      break;
    case "not_found":
      throw workspaceNotFound(workspaceId);
    case "old_generation":
      throw new CoordinatorError(
        409,
        "old_generation",
        "the Workspace is not waiting for this generation of its Workspace Key; another app " +
          "may have made it first, so read the Workspace again; nothing was changed",
      );
    case "members_changed":
      throw new CoordinatorError(
        409,
        "members_changed",
        "the new Workspace Key must be sealed to exactly the Workspace's Members; read the " +
          "Workspace again; nothing was changed",
      );
    default: {
      const _exhaustive: never = added.outcome;
      return _exhaustive;
    }
  }
  const workspace = await listedWorkspace(env, userId, membership);
  if (workspace === null) {
    throw workspaceNotFound(workspaceId);
  }
  return workspace;
}

/**
 * Leaves out anyone Clerk no longer counts, so a Member whose removal webhook never arrived gets
 * no new Workspace Key
 */
async function sealedMembers(env: CloudflareBindings, workspaceId: string): Promise<string[]> {
  return countedMembers(
    env,
    workspaceId,
    await env.WORKSPACE_STATE.getByName(workspaceId).members(),
  );
}

async function listedWorkspace(
  env: CloudflareBindings,
  userId: string,
  membership: Membership,
): Promise<ListedWorkspace | null> {
  const state = env.WORKSPACE_STATE.getByName(membership.workspaceId);
  const workspace = await state.forMember(userId);
  if (workspace === null) {
    return null;
  }
  const listed: ListedWorkspace = { ...workspace, name: membership.name, admin: membership.admin };
  if (workspace.personal) {
    return listed;
  }
  if (workspace.sealedKey === null) {
    await state.markJoined(userId);
  }
  if (workspace.needsGeneration) {
    listed.members = await withPublicKeys(env, await sealedMembers(env, membership.workspaceId));
  }
  if (membership.admin) {
    listed.newMembers = workspace.needsGeneration
      ? []
      : await withPublicKeys(
          env,
          await countedMembers(env, membership.workspaceId, await state.newMembers()),
        );
  }
  return listed;
}

async function withPublicKeys(env: CloudflareBindings, ids: string[]): Promise<MemberToSeal[]> {
  const keys = await Promise.all(
    ids.map(async (id) => ({
      userId: id,
      publicKey: await env.ACCOUNT_STATE.getByName(id).publicKey(),
    })),
  );
  return keys.filter((m): m is MemberToSeal => m.publicKey !== null);
}

async function countedMembers(
  env: CloudflareBindings,
  workspaceId: string,
  ids: string[],
): Promise<string[]> {
  const counted = await Promise.all(
    ids.map(async (id) => ((await membershipOf(env, id, workspaceId)) === null ? null : id)),
  );
  return counted.filter((id) => id !== null);
}

/**
 * Clerk must count `memberId` as a Member. If an Admin's app sealed the key to them first, that
 * one stays
 */
export async function sealForMember(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  member: { memberId: string; generation: number; sealedKey: Hex },
): Promise<void> {
  await requireSharedAdmin(env, userId, workspaceId);
  if ((await membershipOf(env, member.memberId, workspaceId)) === null) {
    throw new CoordinatorError(
      404,
      "member_not_found",
      "this account is no Member of the Workspace; it must accept an invitation first",
    );
  }
  const sealed = await env.WORKSPACE_STATE.getByName(workspaceId).sealForMember(
    member.memberId,
    member.generation,
    member.sealedKey,
  );
  switch (sealed.outcome) {
    case "sealed":
      return;
    case "not_found":
      throw workspaceNotFound(workspaceId);
    case "old_generation":
      throw new CoordinatorError(
        409,
        "old_generation",
        "the Workspace Key was sealed for another generation than the Workspace's, or the " +
          "Workspace waits for a new one; read the Workspace again; nothing was changed",
      );
    default: {
      const _exhaustive: never = sealed.outcome;
      return _exhaustive;
    }
  }
}
