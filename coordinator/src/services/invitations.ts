/**
 * Invitations to shared Workspaces (SPEC §4.2, ADR-0022). Nobody joins a Workspace without
 * consent, and nobody learns from an invitation whether an email address has an account.
 *
 * Clerk keeps the invitations, as its own Organization invitations, and emails each one. An
 * Admin invites an email address with {@link invite}, which answers the same whether or not
 * an account has it. An account sees the invitations Clerk matched to its email addresses
 * with {@link listInvitations}: the Workspace's name, who invited them and the link to
 * accept it at, nothing more. {@link declineInvitation} ends it.
 *
 * Accepting is Clerk's own workflow: the person opens the link, from the app or Clerk's
 * email, and Clerk's hosted pages make them a Member. The Coordinator never adds a Member
 * itself. Clerk's `organizationMembership.created` webhook (`routes/webhooks.ts`) then lets
 * them reach the Workspace at once, and records them as waiting for the Workspace Key, which
 * the first Admin's app to list the Workspace seals to them (`services/workspaces.ts`).
 */

import {
  type PendingInvitation,
  inviteToOrganization,
  pendingInvitations,
  revokeInvitation,
} from "../lib/clerk.ts";
import {
  forgetMemberships,
  membershipOf,
  memberships,
  requireSharedAdmin,
  workspaceNotFound,
} from "./membership.ts";

/** An invitation as the invited account sees it. */
export type Invitation = Omit<PendingInvitation, "id">;

/**
 * Invites `email` to the shared Workspace `workspaceId`, for its Admin `userId`. It answers
 * the same whether or not an account has `email`, whether or not that account is set up,
 * and whether it was invited already or is a Member already.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` or 403 `not_admin` as for
 *   `requireAdmin`, also for a personal Workspace or one that isn't set up; 502
 *   `clerk_failed` if Clerk fails.
 */
export async function invite(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  email: string,
): Promise<void> {
  await requireSharedAdmin(env, userId, workspaceId);
  if ((await env.WORKSPACE_STATE.getByName(workspaceId).get()) === null) {
    throw workspaceNotFound(workspaceId);
  }
  const { accountName } = await memberships(env, userId);
  await inviteToOrganization(env, {
    organizationId: workspaceId,
    email,
    invitedBy: { userId, name: accountName },
  });
}

/**
 * The invitations waiting for `userId`, one per Workspace they aren't a Member of, in
 * Workspace ID order.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk fails.
 */
export async function listInvitations(
  env: CloudflareBindings,
  userId: string,
): Promise<Invitation[]> {
  const [{ workspaces }, pending] = await Promise.all([
    memberships(env, userId),
    pendingInvitations(env, userId),
  ]);
  const joined = new Set(workspaces.map((w) => w.workspaceId));
  const byWorkspace = new Map<string, Invitation>();
  // Clerk lists the newest first, so the newest invitation to each Workspace is kept.
  for (const { id: _, ...invitation } of pending) {
    if (!joined.has(invitation.workspaceId) && !byWorkspace.has(invitation.workspaceId)) {
      byWorkspace.set(invitation.workspaceId, invitation);
    }
  }
  return [...byWorkspace.values()].sort((a, b) => a.workspaceId.localeCompare(b.workspaceId));
}

/**
 * Lets `userId`, whom Clerk says just joined `workspaceId` through an invitation or its
 * dashboard, reach it at once, and records them as waiting for its Workspace Key. Doing it
 * again changes nothing more. Clerk is asked first: one it no longer counts, as when they left
 * again before a late webhook arrived, is not recorded.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk can't be asked.
 */
export async function memberJoined(
  env: CloudflareBindings,
  workspaceId: string,
  userId: string,
): Promise<void> {
  await forgetMemberships(env, userId);
  if ((await membershipOf(env, userId, workspaceId)) !== null) {
    await env.WORKSPACE_STATE.getByName(workspaceId).markJoined(userId);
  }
}

/**
 * Declines `userId`'s invitations to `workspaceId`: Clerk ends them. Declining one that
 * isn't there changes nothing.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk fails.
 */
export async function declineInvitation(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<void> {
  const found = (await pendingInvitations(env, userId)).filter(
    (i) => i.workspaceId === workspaceId,
  );
  await revokeAll(env, userId, found);
}

async function revokeAll(
  env: CloudflareBindings,
  userId: string,
  invitations: PendingInvitation[],
): Promise<void> {
  await Promise.all(
    invitations.map((invitation) =>
      revokeInvitation(env, {
        organizationId: invitation.workspaceId,
        invitationId: invitation.id,
        requestingUserId: userId,
      }),
    ),
  );
}
