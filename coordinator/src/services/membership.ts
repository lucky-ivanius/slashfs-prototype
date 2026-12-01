import type { Reachable } from "../durable-objects/drive-state.ts";
import type { ClerkMemberships } from "../durable-objects/membership-cache.ts";
import { MEMBERSHIP_CACHE_MS } from "../durable-objects/membership-cache.ts";
import { memberships as askClerk } from "../lib/clerk.ts";
import { CoordinatorError } from "../lib/errors.ts";

export type Membership = {
  workspaceId: string;
  personal: boolean;
  name: string | null;
  admin: boolean;
};

export type Memberships = {
  workspaces: Membership[];
  canCreateWorkspaces: boolean;
  accountName: string | null;
};

export function personalWorkspaceId(userId: string): string {
  return userId;
}

/** Reads from Clerk, cached for `MEMBERSHIP_CACHE_MS`, never from the sign-in token */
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
    accountName: clerk.accountName,
  };
}

export async function reachableWorkspaces(
  env: CloudflareBindings,
  userId: string,
): Promise<Reachable> {
  return (await memberships(env, userId)).workspaces.map((w) => w.workspaceId);
}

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
 * @throws {CoordinatorError} 404 `workspace_not_found` for a non-Member, 403 `not_admin` for a
 *   Member who isn't an Admin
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

export async function forgetMemberships(env: CloudflareBindings, userId: string): Promise<void> {
  await env.MEMBERSHIP_CACHE.getByName(userId).forget();
}

/**
 * Reads the same for a Workspace the caller can't reach and one not set up, so nobody learns
 * about Workspaces that aren't theirs
 */
export function workspaceNotFound(workspaceId: string): CoordinatorError {
  return new CoordinatorError(
    404,
    "workspace_not_found",
    `you have no Workspace with ID ${workspaceId}`,
  );
}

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
