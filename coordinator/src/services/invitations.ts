/**
 * Invitations to shared Workspaces (SPEC §4.2, ADR-0022). Nobody joins a Workspace without
 * consent, and nobody learns from an invitation whether an email address has an account.
 *
 * Clerk keeps the invitations, as its own Organization invitations, and emails each one. Only
 * an address that already has an account gets one: Clerk lets anyone with an Organization
 * invitation sign up, which would bypass the invite list. An
 * Admin invites an email address with {@link invite}, which answers the same whether or not
 * an account has it. An account sees the invitations Clerk matched to its email addresses
 * with {@link listInvitations}: the Workspace's name and who invited them, nothing more.
 * {@link acceptInvitation} makes it a Member in Clerk, ends the invitation, and the Workspace
 * records it as waiting for its Workspace Key, which the first Admin's app to list the
 * Workspace seals to it (`services/workspaces.ts`). {@link declineInvitation} ends it.
 *
 * Accepting through the link in Clerk's email makes the account a Member too, and it then
 * waits for the Workspace Key the same way, once its app lists its Workspaces.
 */

import {
  type PendingInvitation,
  addOrganizationMember,
  hasAccount,
  inviteToOrganization,
  pendingInvitations,
  revokeInvitation,
} from "../lib/clerk.ts";
import { CoordinatorError } from "../lib/errors.ts";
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
 * and whether it was invited already or is a Member already. Clerk sends nothing to an
 * address no account has, since its invitations let people sign up past the invite list.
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
  // Clerk lets anyone with an Organization invitation sign up, past the invite list, so an
  // address with no account gets none. The answer is the same.
  if (!(await hasAccount(env, email))) {
    return;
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
 * Accepts `userId`'s invitation to the shared Workspace `workspaceId`: makes them a Member in
 * Clerk, ends the invitation, and records them as waiting for the Workspace Key.
 *
 * An invitation an Admin sent through the Coordinator counts only while that Admin is still
 * one; otherwise it is ended. Nothing changes before Clerk makes them a Member, so if Clerk
 * fails, the invitation stays.
 *
 * @throws {CoordinatorError} 404 `invitation_not_found` if none is waiting for them from
 *   someone who is still an Admin; 409 `account_not_set_up` if they have no public key yet,
 *   so no Workspace Key could be sealed to them; 502 `clerk_failed` if Clerk fails.
 */
export async function acceptInvitation(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<void> {
  const found = (await pendingInvitations(env, userId)).filter(
    (i) => i.workspaceId === workspaceId,
  );
  const counted = await Promise.all(
    found.map(async (invitation) =>
      invitation.invitedBy === null
        ? true
        : ((await membershipOf(env, invitation.invitedBy.userId, workspaceId))?.admin ?? false),
    ),
  );
  if (!counted.some(Boolean)) {
    // Sent by someone who is no longer an Admin, so they no longer count.
    await revokeAll(env, userId, found);
    throw new CoordinatorError(
      404,
      "invitation_not_found",
      `you have no invitation to the Workspace with ID ${workspaceId}`,
    );
  }
  if ((await env.ACCOUNT_STATE.getByName(userId).publicKey()) === null) {
    throw new CoordinatorError(
      409,
      "account_not_set_up",
      "set slashfs up before you join a Workspace; nothing was changed",
    );
  }
  await addOrganizationMember(env, { organizationId: workspaceId, userId });
  await forgetMemberships(env, userId);
  await env.WORKSPACE_STATE.getByName(workspaceId).markJoined(userId);
  await revokeAll(env, userId, found);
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
