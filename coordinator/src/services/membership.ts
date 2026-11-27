/**
 * Which Workspaces an account can reach, and which it is an Admin of (SPEC §4.2, ADR-0016).
 * Every route that reads or changes a Workspace or a Drive asks here first, and never takes
 * membership from a sign-in token: Clerk's OAuth access tokens last a day and name at most
 * one Organization.
 *
 * Every account reaches its personal Workspace, whose ID is its Clerk user ID, and is its
 * Admin. Shared Workspaces are Clerk Organizations. Which ones an account belongs to, and
 * whether it is an `org:admin` of each, comes from Clerk's Backend API, kept for 5 minutes in
 * the account's {@link MembershipCache}. {@link forgetMemberships} drops that at once, for a
 * change the Coordinator made itself.
 */

import type { Reachable } from "../durable-objects/drive-state.ts";
import type { ClerkMemberships } from "../durable-objects/membership-cache.ts";
import { MEMBERSHIP_CACHE_MS } from "../durable-objects/membership-cache.ts";
import { memberships as askClerk } from "../lib/clerk.ts";
import { CoordinatorError } from "../lib/errors.ts";

/** One Workspace an account is a Member of. */
export type Membership = {
  workspaceId: string;
  /** Whether it is the account's personal Workspace. */
  personal: boolean;
  /** The Organization's name in Clerk, or null for the personal Workspace. */
  name: string | null;
  /** Whether the account is one of its Admins, who add Members and Agents. */
  admin: boolean;
};

/**
 * An account's Workspaces, its personal one first, whether it may make more, and, from Clerk,
 * its verified email addresses and its name.
 */
export type Memberships = {
  workspaces: Membership[];
  canCreateWorkspaces: boolean;
  emails: string[];
  accountName: string | null;
};

/** The ID of `userId`'s personal Workspace. */
export function personalWorkspaceId(userId: string): string {
  return userId;
}

/**
 * Every Workspace `userId` is a Member of, their personal one first.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk must be asked and can't be.
 */
export async function memberships(env: CloudflareBindings, userId: string): Promise<Memberships> {
  const clerk = await clerkMemberships(env, userId);
  const personal: Membership = {
    workspaceId: personalWorkspaceId(userId),
    personal: true,
    name: null,
    admin: true,
  };
  return {
    workspaces: [personal, ...clerk.organizations.map((o) => ({ ...o, personal: false }))],
    canCreateWorkspaces: clerk.canCreateWorkspaces,
    emails: clerk.emails,
    accountName: clerk.accountName,
  };
}

/**
 * The IDs of every Workspace `userId` is a Member of.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk must be asked and can't be.
 */
export async function reachableWorkspaces(
  env: CloudflareBindings,
  userId: string,
): Promise<Reachable> {
  return (await memberships(env, userId)).workspaces.map((w) => w.workspaceId);
}

/**
 * `userId`'s membership of `workspaceId`, or null if they aren't a Member. Their personal
 * Workspace needs no word from Clerk.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk must be asked and can't be.
 */
export async function membershipOf(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<Membership | null> {
  if (workspaceId === personalWorkspaceId(userId)) {
    return { workspaceId, personal: true, name: null, admin: true };
  }
  const { workspaces } = await memberships(env, userId);
  return workspaces.find((w) => w.workspaceId === workspaceId) ?? null;
}

/**
 * Lets the call through only if `userId` is an Admin of `workspaceId`, and returns their
 * membership.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` if they aren't a Member, so nobody
 *   learns about Workspaces that aren't theirs; 403 `not_admin` for a Member who isn't an
 *   Admin; 502 `clerk_failed` if Clerk can't be asked.
 */
export async function requireAdmin(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<Membership> {
  const membership = await membershipOf(env, userId, workspaceId);
  if (membership === null) {
    throw workspaceNotFound(workspaceId);
  }
  if (!membership.admin) {
    throw new CoordinatorError(
      403,
      "not_admin",
      "only the Workspace's Admins can do this; nothing was changed",
    );
  }
  return membership;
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

/** Forgets what Clerk said about `userId`, so their next call asks again. */
export async function forgetMemberships(env: CloudflareBindings, userId: string): Promise<void> {
  await env.MEMBERSHIP_CACHE.getByName(userId).forget();
}

/**
 * The refusal for a Workspace the caller can't reach or that isn't set up. Both read the same,
 * so nobody learns about Workspaces that aren't theirs.
 */
export function workspaceNotFound(workspaceId: string): CoordinatorError {
  return new CoordinatorError(
    404,
    "workspace_not_found",
    `you have no Workspace with ID ${workspaceId}`,
  );
}

/** What Clerk says about `userId`, from the cache while it is good. */
async function clerkMemberships(
  env: CloudflareBindings,
  userId: string,
): Promise<ClerkMemberships> {
  const now = Date.now();
  const cache = env.MEMBERSHIP_CACHE.getByName(userId);
  const recalled = await cache.recall(now);
  if (recalled.outcome === "hit") {
    return recalled.memberships;
  }
  const fresh = await askClerk(env, userId);
  await cache.remember(fresh, now + MEMBERSHIP_CACHE_MS, recalled.version);
  return fresh;
}
