import { createClerkClient } from "@clerk/backend";
import { isClerkAPIResponseError } from "@clerk/backend/errors";

import type { ClerkMemberships } from "../durable-objects/membership-cache.ts";
import { CoordinatorError, errorMessage } from "./errors.ts";

export type AgentClaim = { workspaceId: string; agentId: string };

const AGENT_CLAIM = "slashfs_agent_id";
const WORKSPACE_CLAIM = "slashfs_workspace_id";

const ADMIN_ROLE = "org:admin";

const MEMBER_ROLE = "org:member";

export type VerifiedKey = {
  id: string;
  subject: string;
  claim: AgentClaim | null;
};

export type NewKey = { id: string; secret: string };

function clerk(env: CloudflareBindings) {
  return createClerkClient({ secretKey: env.CLERK_SECRET_KEY });
}

/** Makes an Agent's API key, which never expires. Its secret is returned only here */
export async function createAgentKey(
  env: CloudflareBindings,
  options: { claim: AgentClaim; name: string; createdBy: string },
): Promise<NewKey> {
  const { claim, name, createdBy } = options;
  try {
    const key = await clerk(env).apiKeys.create({
      name,
      subject: claim.workspaceId,
      claims: { [AGENT_CLAIM]: claim.agentId, [WORKSPACE_CLAIM]: claim.workspaceId },
      createdBy,
      secondsUntilExpiration: null,
    });
    if (key.secret === undefined) {
      throw new Error("Clerk made the API key but sent no secret");
    }
    return { id: key.id, secret: key.secret };
  } catch (error) {
    throw clerkFailed("making the Agent's API key", error);
  }
}

/** A key Clerk no longer has counts as revoked */
export async function revokeAgentKey(env: CloudflareBindings, apiKeyId: string): Promise<void> {
  try {
    await clerk(env).apiKeys.revoke({ apiKeyId, revocationReason: "the Agent was removed" });
  } catch (error) {
    if (isClerkAPIResponseError(error) && error.status === 404) {
      return;
    }
    throw clerkFailed("revoking the Agent's API key", error);
  }
}

/**
 * Returns null for a key Clerk refuses: unknown, revoked or expired. `claim` is null for a key not
 * made for an Agent, such as a user's own
 */
export async function verifyKey(
  env: CloudflareBindings,
  secret: string,
): Promise<VerifiedKey | null> {
  try {
    const key = await clerk(env).apiKeys.verify(secret);
    return { id: key.id, subject: key.subject, claim: agentClaim(key.claims) };
  } catch (error) {
    if (isClerkAPIResponseError(error) && error.status >= 400 && error.status < 500) {
      return null;
    }
    throw clerkFailed("checking the Agent token", error);
  }
}

const MAX_ORGANIZATIONS = 100;

export async function memberships(
  env: CloudflareBindings,
  userId: string,
): Promise<ClerkMemberships> {
  try {
    const client = clerk(env);
    const [list, user] = await Promise.all([
      client.users.getOrganizationMembershipList({ userId, limit: MAX_ORGANIZATIONS }),
      client.users.getUser(userId),
    ]);
    return {
      organizations: list.data.map((membership) => ({
        workspaceId: membership.organization.id,
        name: membership.organization.name,
        admin: membership.role === ADMIN_ROLE,
      })),
      canCreateWorkspaces: user.createOrganizationEnabled,
      accountName: user.fullName ?? user.primaryEmailAddress?.emailAddress ?? null,
    };
  } catch (error) {
    throw clerkFailed("reading your Workspaces", error);
  }
}

export async function createOrganization(
  env: CloudflareBindings,
  options: { name: string; createdBy: string },
): Promise<string> {
  try {
    const organization = await clerk(env).organizations.createOrganization(options);
    return organization.id;
  } catch (error) {
    throw clerkFailed("making the Workspace", error);
  }
}

const INVITED_BY = "slashfs_invited_by";
const INVITED_BY_NAME = "slashfs_invited_by_name";

const NOTHING_TO_SEND = new Set(["already_a_member_in_organization", "duplicate_record"]);

const MAX_INVITATIONS = 100;

export type PendingInvitation = {
  id: string;
  workspaceId: string;
  name: string;
  invitedBy: { userId: string; name: string | null } | null;
  invitedAt: number;
  acceptUrl: string | null;
};

/** Clerk emails the invitation. An address already invited, or already a Member, changes nothing */
export async function inviteToOrganization(
  env: CloudflareBindings,
  options: {
    organizationId: string;
    email: string;
    invitedBy: { userId: string; name: string | null };
  },
): Promise<void> {
  const { organizationId, email, invitedBy } = options;
  try {
    await clerk(env).organizations.createOrganizationInvitation({
      organizationId,
      emailAddress: email,
      role: MEMBER_ROLE,
      inviterUserId: invitedBy.userId,
      privateMetadata: { [INVITED_BY]: invitedBy.userId, [INVITED_BY_NAME]: invitedBy.name },
    });
  } catch (error) {
    if (isClerkAPIResponseError(error) && error.errors.some((e) => NOTHING_TO_SEND.has(e.code))) {
      return;
    }
    throw clerkFailed("sending the invitation", error);
  }
}

export async function pendingInvitations(
  env: CloudflareBindings,
  userId: string,
): Promise<PendingInvitation[]> {
  try {
    const list = await clerk(env).users.getOrganizationInvitationList({
      userId,
      status: "pending",
      limit: MAX_INVITATIONS,
    });
    return list.data.map((invitation) => {
      const metadata: Record<string, unknown> = invitation.privateMetadata ?? {};
      const sender = metadata[INVITED_BY];
      const senderName = metadata[INVITED_BY_NAME];
      return {
        id: invitation.id,
        workspaceId: invitation.organizationId,
        name: invitation.publicOrganizationData?.name ?? invitation.organizationId,
        invitedBy:
          typeof sender === "string"
            ? { userId: sender, name: typeof senderName === "string" ? senderName : null }
            : null,
        invitedAt: invitation.createdAt,
        acceptUrl: invitation.url,
      };
    });
  } catch (error) {
    throw clerkFailed("reading your invitations", error);
  }
}

/** An invitation that is gone or no longer pending counts as ended */
export async function revokeInvitation(
  env: CloudflareBindings,
  options: { organizationId: string; invitationId: string; requestingUserId: string },
): Promise<void> {
  try {
    await clerk(env).organizations.revokeOrganizationInvitation(options);
  } catch (error) {
    if (isClerkAPIResponseError(error) && error.status >= 400 && error.status < 500) {
      return;
    }
    throw clerkFailed("ending the invitation", error);
  }
}

function agentClaim(claims: Record<string, unknown> | null): AgentClaim | null {
  const agentId = claims?.[AGENT_CLAIM];
  const workspaceId = claims?.[WORKSPACE_CLAIM];
  return typeof agentId === "string" && typeof workspaceId === "string"
    ? { agentId, workspaceId }
    : null;
}

function clerkFailed(what: string, error: unknown): CoordinatorError {
  console.error(`${what} failed`, error);
  return new CoordinatorError(502, "clerk_failed", `${what} failed: ${errorMessage(error)}`);
}
