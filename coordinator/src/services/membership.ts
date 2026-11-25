/**
 * Which Workspaces an account can reach, and which it is an Admin of (SPEC §4.2, ADR-0016).
 * Every route that reads or changes a Workspace or a Drive asks here first, and never takes
 * membership from a sign-in token.
 *
 * Today that is only the account's personal Workspace, whose ID is its Clerk user ID, and
 * whose Admin it is. Shared Workspaces, which are Clerk Organizations, add the account's
 * memberships from Clerk, and their `org:admin` members as Admins.
 */

import type { Reachable } from "../durable-objects/drive-state.ts";

/** The ID of `userId`'s personal Workspace. */
export function personalWorkspaceId(userId: string): string {
  return userId;
}

/** Every Workspace `userId` is a Member of. */
export function reachableWorkspaces(userId: string): Reachable {
  return [personalWorkspaceId(userId)];
}

/** Whether `userId` is an Admin of `workspaceId`, who adds and removes its Agents. */
export function isAdmin(userId: string, workspaceId: string): boolean {
  return workspaceId === personalWorkspaceId(userId);
}
