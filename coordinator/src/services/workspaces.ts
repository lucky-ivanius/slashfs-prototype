/**
 * The Workspaces an account can reach (SPEC §4.2, ADR-0016), each kept in its own
 * {@link WorkspaceState}. A Workspace the caller can't reach answers like one that doesn't
 * exist.
 *
 * A shared Workspace is a Clerk Organization. {@link createSharedWorkspace} makes the
 * Organization, whose first Admin is the caller, and {@link setUpSharedWorkspace} then keeps
 * its Workspace Key, which the caller's Mac sealed to their own public key once it knew the
 * Organization's ID. An Admin adds a Member by the email of their slashfs account:
 * {@link findAccount} gives the account's public key, the Admin's Mac seals the Workspace Key
 * to it, and {@link addMember} keeps that and makes the account a Member in Clerk.
 */

import type { Hex } from "viem";

import type {
  NewWorkspaceGeneration,
  WorkspaceRecord,
} from "../durable-objects/workspace-state.ts";
import { addOrganizationMember, createOrganization, findUserByEmail } from "../lib/clerk.ts";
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
 * it needs a new generation of its Workspace Key, the Members to seal it to.
 */
export type ListedWorkspace = WorkspaceRecord &
  Pick<Membership, "name" | "admin"> & { members?: MemberToSeal[] };

/** A Member a new Workspace Key is to be sealed to. */
export type MemberToSeal = { userId: string; publicKey: Hex };

/** The caller's Workspaces that are set up, and whether they may make more. */
export type WorkspaceList = { workspaces: ListedWorkspace[]; canCreateWorkspaces: boolean };

/** An account an Admin can add to a Workspace: its ID and the public key to seal to. */
export type FoundAccount = { userId: string; publicKey: Hex };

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
  const ids = await env.WORKSPACE_STATE.getByName(workspaceId).members();
  const counted = await Promise.all(
    ids.map(async (id) => ((await membershipOf(env, id, workspaceId)) === null ? null : id)),
  );
  return counted.filter((id) => id !== null);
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
  if (workspace.needsGeneration) {
    const ids = await sealedMembers(env, membership.workspaceId);
    const keys = await Promise.all(
      ids.map(async (id) => ({
        userId: id,
        publicKey: await env.ACCOUNT_STATE.getByName(id).publicKey(),
      })),
    );
    listed.members = keys.filter((m): m is MemberToSeal => m.publicKey !== null);
  }
  return listed;
}

/**
 * The slashfs account whose email address is `email`, with its public key, for an Admin of
 * the shared Workspace `workspaceId` to add.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` or 403 `not_admin` as for
 *   {@link requireAdmin}, and for a personal Workspace; 404 `account_not_found` if no account
 *   has this email; 409 `account_not_set_up` if it has never set slashfs up, so it has no
 *   public key yet.
 */
export async function findAccount(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  email: string,
): Promise<FoundAccount> {
  await requireSharedAdmin(env, userId, workspaceId);
  const found = await findUserByEmail(env, email);
  if (found === null) {
    throw new CoordinatorError(404, "account_not_found", "no slashfs account has this email");
  }
  const publicKey = await env.ACCOUNT_STATE.getByName(found).publicKey();
  if (publicKey === null) {
    throw new CoordinatorError(
      409,
      "account_not_set_up",
      "this account hasn't set slashfs up yet; they need to open slashfs and sign in first",
    );
  }
  return { userId: found, publicKey };
}

/**
 * Makes `memberId` a Member of the shared Workspace `workspaceId`, for its Admin `userId`,
 * with the Workspace Key sealed to their public key for `generation`. Adding a Member again
 * keeps the new seal.
 *
 * The sealed key is kept before Clerk is asked, so a Member never exists without a key. If
 * Clerk fails, the key opens nothing: the Coordinator hands it only to a Member.
 *
 * @throws {CoordinatorError} as for {@link requireAdmin}, and 404 `workspace_not_found` for a
 *   personal Workspace or one that isn't set up; 409 `old_generation` if it was sealed for
 *   another generation than the Workspace's; 404 `account_not_found` if `memberId` has no
 *   public key; 502 `clerk_failed` if Clerk fails.
 */
export async function addMember(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  member: { memberId: string; generation: number; sealedKey: Hex },
): Promise<void> {
  await requireSharedAdmin(env, userId, workspaceId);
  if ((await env.ACCOUNT_STATE.getByName(member.memberId).publicKey()) === null) {
    throw new CoordinatorError(404, "account_not_found", "no slashfs account has this ID");
  }
  const sealed = await env.WORKSPACE_STATE.getByName(workspaceId).sealForMember(
    member.memberId,
    member.generation,
    member.sealedKey,
  );
  switch (sealed.outcome) {
    case "sealed":
      break;
    case "not_found":
      throw workspaceNotFound(workspaceId);
    case "old_generation":
      throw new CoordinatorError(
        409,
        "old_generation",
        "the Workspace Key was sealed for another Drive Key Generation than the Workspace's; " +
          "read the Workspace again; nothing was changed",
      );
    default: {
      const _exhaustive: never = sealed.outcome;
      return _exhaustive;
    }
  }
  await addOrganizationMember(env, { organizationId: workspaceId, userId: member.memberId });
  // The new Member reaches the Workspace now, not once their kept answer runs out.
  await forgetMemberships(env, member.memberId);
}

/**
 * Lets the call through only for an Admin of a shared Workspace.
 *
 * @throws {CoordinatorError} as for {@link requireAdmin}, and 404 `workspace_not_found` for
 *   the caller's personal Workspace, which has no other Members.
 */
async function requireSharedAdmin(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<void> {
  const membership = await requireAdmin(env, userId, workspaceId);
  if (membership.personal) {
    throw workspaceNotFound(workspaceId);
  }
}
