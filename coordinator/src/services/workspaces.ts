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

import type { WorkspaceRecord } from "../durable-objects/workspace-state.ts";
import { addOrganizationMember, createOrganization, findUserByEmail } from "../lib/clerk.ts";
import { CoordinatorError } from "../lib/errors.ts";
import {
  type Membership,
  forgetMemberships,
  memberships,
  personalWorkspaceId,
  requireAdmin,
  workspaceNotFound,
} from "./membership.ts";

/** What setting a Workspace up did: `created` is false when a retry found it set up. */
export type CreatedWorkspace = { created: boolean; workspace: ListedWorkspace };

/** A Workspace as one of its Members lists it: its keys, its name and their role. */
export type ListedWorkspace = WorkspaceRecord & Pick<Membership, "name" | "admin">;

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
    workspaces.map(async (membership): Promise<ListedWorkspace | null> => {
      const workspace = await env.WORKSPACE_STATE.getByName(membership.workspaceId).forMember(
        userId,
      );
      return workspace === null
        ? null
        : { ...workspace, name: membership.name, admin: membership.admin };
    }),
  );
  return { workspaces: listed.filter((w) => w !== null), canCreateWorkspaces };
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
