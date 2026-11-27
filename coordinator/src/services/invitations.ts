/**
 * Invitations to shared Workspaces (SPEC §4.2, ADR-0022). Nobody joins a Workspace without
 * consent, and nobody learns from an invitation whether an email address has an account.
 *
 * An Admin invites an email address with {@link invite}, which answers the same whether or
 * not an account has it, and keeps the invitation in that address's {@link InvitationBox}.
 * An account sees the invitations sent to its verified email addresses with
 * {@link listInvitations}: the Workspace's name and who invited them, nothing more.
 * {@link acceptInvitation} makes it a Member in Clerk, and the Workspace records it as
 * waiting for its Workspace Key, which the first Admin's app to list the Workspace seals to
 * it (`services/workspaces.ts`). {@link declineInvitation} forgets the invitation.
 */

import type { Invitation } from "../durable-objects/invitation-box.ts";
import { addOrganizationMember } from "../lib/clerk.ts";
import { CoordinatorError } from "../lib/errors.ts";
import {
  forgetMemberships,
  membershipOf,
  memberships,
  requireSharedAdmin,
  workspaceNotFound,
} from "./membership.ts";

/**
 * Invites `email` to the shared Workspace `workspaceId`, for its Admin `userId`. It answers
 * the same whether or not an account has `email`, and whether or not that account is set up.
 * Inviting again replaces the invitation.
 *
 * @throws {CoordinatorError} 404 `workspace_not_found` or 403 `not_admin` as for
 *   `requireAdmin`, also for a personal Workspace or one that isn't set up; 409
 *   `too_many_invitations` if the address has as many invitations as it may keep; 502
 *   `clerk_failed` if Clerk must be asked and can't be.
 */
export async function invite(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
  email: string,
): Promise<void> {
  const membership = await requireSharedAdmin(env, userId, workspaceId);
  if ((await env.WORKSPACE_STATE.getByName(workspaceId).get()) === null) {
    throw workspaceNotFound(workspaceId);
  }
  const { accountName } = await memberships(env, userId);
  const invited = await env.INVITATION_BOX.getByName(email).invite({
    workspaceId,
    name: membership.name ?? workspaceId,
    invitedBy: { userId, name: accountName },
    invitedAt: Date.now(),
  });
  if (invited.outcome === "full") {
    throw new CoordinatorError(
      409,
      "too_many_invitations",
      "this email address has too many invitations waiting; nothing was sent",
    );
  }
}

/**
 * The invitations sent to `userId`'s verified email addresses, to Workspaces they aren't a
 * Member of, in Workspace ID order.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk must be asked and can't be.
 */
export async function listInvitations(
  env: CloudflareBindings,
  userId: string,
): Promise<Invitation[]> {
  const { workspaces, emails } = await memberships(env, userId);
  const joined = new Set(workspaces.map((w) => w.workspaceId));
  const boxes = await Promise.all(
    emails.map((email) => env.INVITATION_BOX.getByName(email).list()),
  );
  const byWorkspace = new Map<string, Invitation>();
  for (const invitation of boxes.flat()) {
    const kept = byWorkspace.get(invitation.workspaceId);
    if (!joined.has(invitation.workspaceId) && (kept?.invitedAt ?? -1) < invitation.invitedAt) {
      byWorkspace.set(invitation.workspaceId, invitation);
    }
  }
  return [...byWorkspace.values()].sort((a, b) => a.workspaceId.localeCompare(b.workspaceId));
}

/**
 * Accepts `userId`'s invitation to the shared Workspace `workspaceId`: makes them a Member in
 * Clerk, forgets the invitation, and records them as waiting for the Workspace Key.
 *
 * An invitation counts only while the Admin who sent it is still one; otherwise it is
 * forgotten. Clerk is asked before anything changes, so if it fails, the invitation stays.
 *
 * @throws {CoordinatorError} 404 `invitation_not_found` if none was sent to any of their
 *   verified email addresses by someone who is still an Admin; 409 `account_not_set_up` if
 *   they have no public key yet, so no Workspace Key could be sealed to them; 502
 *   `clerk_failed` if Clerk fails.
 */
export async function acceptInvitation(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<void> {
  const { emails } = await memberships(env, userId);
  const found = await Promise.all(
    emails.map((email) => env.INVITATION_BOX.getByName(email).get(workspaceId)),
  );
  const senders = await Promise.all(
    found.map(async (invitation) =>
      invitation === null
        ? false
        : ((await membershipOf(env, invitation.invitedBy.userId, workspaceId))?.admin ?? false),
    ),
  );
  if (!senders.some(Boolean)) {
    if (found.some((invitation) => invitation !== null)) {
      // Sent by someone who is no longer an Admin, so it no longer counts.
      await removeInvitations(env, emails, workspaceId);
    }
    throw invitationNotFound(workspaceId);
  }
  if ((await env.ACCOUNT_STATE.getByName(userId).publicKey()) === null) {
    throw new CoordinatorError(
      409,
      "account_not_set_up",
      "set slashfs up on this Mac before you join a Workspace; nothing was changed",
    );
  }
  await addOrganizationMember(env, { organizationId: workspaceId, userId });
  await forgetMemberships(env, userId);
  await env.WORKSPACE_STATE.getByName(workspaceId).markJoined(userId);
  await removeInvitations(env, emails, workspaceId);
}

/**
 * Declines `userId`'s invitation to `workspaceId`: forgets it, from every one of their
 * verified email addresses. Declining one that isn't there changes nothing.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk must be asked and can't be.
 */
export async function declineInvitation(
  env: CloudflareBindings,
  userId: string,
  workspaceId: string,
): Promise<void> {
  const { emails } = await memberships(env, userId);
  await removeInvitations(env, emails, workspaceId);
}

async function removeInvitations(
  env: CloudflareBindings,
  emails: string[],
  workspaceId: string,
): Promise<void> {
  await Promise.all(emails.map((email) => env.INVITATION_BOX.getByName(email).remove(workspaceId)));
}

function invitationNotFound(workspaceId: string): CoordinatorError {
  return new CoordinatorError(
    404,
    "invitation_not_found",
    `you have no invitation to the Workspace with ID ${workspaceId}`,
  );
}
