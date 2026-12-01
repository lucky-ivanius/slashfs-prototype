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

export type Invitation = Omit<PendingInvitation, "id">;

/** Answers the same whether or not an account has `email`, so nobody learns who has one */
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
  for (const { id: _, ...invitation } of pending) {
    if (!joined.has(invitation.workspaceId) && !byWorkspace.has(invitation.workspaceId)) {
      byWorkspace.set(invitation.workspaceId, invitation);
    }
  }
  return [...byWorkspace.values()].sort((a, b) => a.workspaceId.localeCompare(b.workspaceId));
}

/** Safe to repeat. Asks Clerk first, so someone who already left again is not recorded */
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
