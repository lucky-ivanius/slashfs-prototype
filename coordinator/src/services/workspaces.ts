/**
 * The Workspaces an account can reach (SPEC §4.2, ADR-0016), each kept in its own
 * {@link WorkspaceState}. A Workspace the caller can't reach answers like one that doesn't
 * exist.
 *
 * A shared Workspace is a Clerk Organization. {@link createSharedWorkspace} makes the
 * Organization, whose first Admin is the caller, and {@link setUpSharedWorkspace} then keeps
 * its Workspace Key, which the caller's Mac sealed to their own public key once it knew the
 * Organization's ID. Members join by accepting an invitation (`services/invitations.ts`,
 * ADR-0022). Each then waits until an Admin's app, listing the Workspace, sees them in
 * `newMembers` and seals the Workspace Key to them, which {@link sealForMember} keeps.
 */

import type { Hex } from "viem";

import type {
  NewWorkspaceGeneration,
  WorkspaceRecord,
} from "../durable-objects/workspace-state.ts";
import { createOrganization } from "../lib/clerk.ts";
import { CoordinatorError } from "../lib/errors.ts";
import {
  type Membership,
  forgetMemberships,
  membershipOf,
  memberships,
  personalWorkspaceId,
  requireAdmin,
  workspaceNotFound,
} from "./membership.ts";

/** What setting a Workspace up did: `created` is false when a retry found it set up. */
export type CreatedWorkspace = { created: boolean; workspace: ListedWorkspace };

/**
 * A Workspace as one of its Members lists it: its keys, its name and their role, and, while
 * it needs a new generation of its Workspace Key, the Members to seal it to. A shared one
 * listed for an Admin has `newMembers`, the Members waiting for the Workspace Key, which is
 * empty while it needs a new generation.
 */
export type ListedWorkspace = WorkspaceRecord &
  Pick<Membership, "name" | "admin"> & { members?: MemberToSeal[]; newMembers?: MemberToSeal[] };

/** A Member a new Workspace Key is to be sealed to. */
export type MemberToSeal = { userId: string; publicKey: Hex };

/** The caller's Workspaces that are set up, and whether they may make more. */
export type WorkspaceList = { workspaces: ListedWorkspace[]; canCreateWorkspaces: boolean };

/**
 * Sets up `userId`'s personal Workspace, at the first Drive Key Generation, with its
 * Workspace Key wrapped under their Master Key. A retry with the same key changes nothing.
 *
 * @throws {CoordinatorError} 409 `workspace_exists` if it was set up with another key.
 */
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

/**
 * Makes a Clerk Organization called `name`, whose first Admin is `userId`, and returns its
 * ID. The Workspace is not set up until {@link setUpSharedWorkspace} keeps its key.
 *
 * @throws {CoordinatorError} 403 `workspaces_off` if Clerk doesn't let `userId` create
 *   Organizations, as in the alpha; 502 `clerk_failed` if Clerk fails.
 */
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
  // Clerk made the caller its Admin, which an answer kept from before can't know.
  await forgetMemberships(env, userId);
  return { workspaceId, name };
}

/**
 * Sets up the shared Workspace `workspaceId`, for its Admin `userId`, at the first Drive Key
 * Generation, with the Workspace Key sealed to their own public key. A retry with the same
 * key changes nothing.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` if `userId` is no Member of it, or it
 *   is their personal Workspace; 403 `not_admin` for a Member who isn't an Admin; 409
 *   `workspace_exists` if it was set up already with another key.
 */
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

/** Every Workspace `userId` can reach that is set up, their personal one first. */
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

/**
 * Keeps the next generation of the shared Workspace `workspaceId`'s Workspace Key, which the
 * Member `userId`'s app made once a Member was removed (ADR-0017), and returns the Workspace
 * as `userId` sees it then.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` if `userId` is no Member of it, or it
 *   is personal or not set up; 409 `old_generation` if it needs no new generation or is not
 *   at the one before, as when another app made it first; 409 `members_changed` if it isn't
 *   sealed to exactly the Members the Workspace keeps a key for. Nothing changes then.
 */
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
 * The Members of the shared Workspace `workspaceId` it keeps a sealed Workspace Key for, but
 * only those Clerk still counts, so a Member whose removal webhook never arrived gets no new
 * Workspace Key (ADR-0017).
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk must be asked and can't be.
 */
async function sealedMembers(env: CloudflareBindings, workspaceId: string): Promise<string[]> {
  return countedMembers(
    env,
    workspaceId,
    await env.WORKSPACE_STATE.getByName(workspaceId).members(),
  );
}

/** The Workspace of `membership` as `userId` lists it, or null if it isn't set up. */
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
    // Clerk counts them, so they wait for the key, however they joined.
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

/** Each of `ids` with its public key, leaving out any account with none. */
async function withPublicKeys(env: CloudflareBindings, ids: string[]): Promise<MemberToSeal[]> {
  const keys = await Promise.all(
    ids.map(async (id) => ({
      userId: id,
      publicKey: await env.ACCOUNT_STATE.getByName(id).publicKey(),
    })),
  );
  return keys.filter((m): m is MemberToSeal => m.publicKey !== null);
}

/**
 * Those of `ids` whom Clerk counts as Members of `workspaceId`.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk must be asked and can't be.
 */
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
 * Keeps the Workspace Key of the shared Workspace `workspaceId`, sealed by its Admin `userId`'s
 * app to the Member `memberId` for `generation`, once they joined. If an Admin's app sealed
 * it to them first, that one stays.
 *
 * @throws {CoordinatorError} as for {@link requireAdmin}, and 404 `workspace_not_found` for a
 *   personal Workspace or one that isn't set up; 404 `member_not_found` if Clerk doesn't
 *   count `memberId` as a Member, as before they accept an invitation; 409 `old_generation`
 *   if it was sealed for another generation than the Workspace's.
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
        "the Workspace Key was sealed for another generation than the Workspace's; read the " +
          "Workspace again; nothing was changed",
      );
    default: {
      const _exhaustive: never = sealed.outcome;
      return _exhaustive;
    }
  }
}

/**
 * Lets the call through only for an Admin of a shared Workspace.
 *
 * @throws {CoordinatorError} as for {@link requireAdmin}, and 404 `workspace_not_found` for
 *   the caller's personal Workspace, which has no other Members.
 */
export async function requireSharedAdmin(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<Membership> {
  const membership = await requireAdmin(env, userId, workspaceId);
  if (membership.personal) {
    throw workspaceNotFound(workspaceId);
  }
  return membership;
}
