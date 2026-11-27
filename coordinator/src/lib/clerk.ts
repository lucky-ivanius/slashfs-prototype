/**
 * Clerk's Backend API, for what Clerk keeps that the Coordinator needs.
 *
 * Shared Workspaces are Clerk Organizations, whose `org:admin` members are their Admins
 * (SPEC §4.2, ADR-0016). {@link memberships} reads which an account belongs to,
 * {@link createOrganization} makes one and {@link addOrganizationMember} adds a Member who
 * accepted an invitation. Clerk keeps the invitations (ADR-0022): {@link inviteToOrganization}
 * sends one, which Clerk also emails, only to an address {@link hasAccount} finds, because
 * Clerk lets anyone with an invitation sign up past the invite list; {@link pendingInvitations} reads those waiting for an
 * account, and {@link revokeInvitation} ends one.
 *
 * Agents sign in with Clerk API keys (ADR-0018). Each Agent's key names the Workspace as its
 * subject: the Clerk user for a personal Workspace, the Organization for a shared one. Its
 * claims name the Agent and its Workspace ({@link AgentClaim}). Clerk lets users make their
 * own API keys through its Frontend API, so a key without the claim is not an Agent's, and
 * the Coordinator also checks that the key is the one it made for the Agent the claim names.
 */

import { createClerkClient } from "@clerk/backend";
import { isClerkAPIResponseError } from "@clerk/backend/errors";

import type { ClerkMemberships } from "../durable-objects/membership-cache.ts";
import { CoordinatorError, errorMessage } from "./errors.ts";

/** The claims the Coordinator puts on every Agent's API key. Clerk keeps the keys as given. */
export type AgentClaim = { workspaceId: string; agentId: string };

const AGENT_CLAIM = "slashfs_agent_id";
const WORKSPACE_CLAIM = "slashfs_workspace_id";

/** The role of an Organization's Admins: Clerk's default admin role. */
const ADMIN_ROLE = "org:admin";

/** The role a Member the Coordinator adds gets: Clerk's default member role. */
const MEMBER_ROLE = "org:member";

/** An Agent's API key, as Clerk verified it. */
export type VerifiedKey = {
  /** Clerk's ID for the key. */
  id: string;
  /** The user or Organization the key belongs to. */
  subject: string;
  /** The Agent the key was made for, or null if it carries no Agent claim. */
  claim: AgentClaim | null;
};

/** A new API key: its ID, and its secret, which Clerk shows only now. */
export type NewKey = { id: string; secret: string };

function clerk(env: CloudflareBindings) {
  return createClerkClient({ secretKey: env.CLERK_SECRET_KEY });
}

/**
 * Makes the API key an Agent signs in with. It never expires (ADR-0018).
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses or can't be reached.
 */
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

/**
 * Revokes an Agent's API key, which Clerk applies at once. A key Clerk no longer has counts
 * as revoked.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses or can't be reached.
 */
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
 * Asks Clerk whether `secret` is a valid API key. Returns null for one Clerk refuses:
 * unknown, revoked or expired.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk can't be reached or fails.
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

/**
 * The most Organizations one account's memberships are read for. Clerk's free plan keeps 100
 * Organizations in all.
 */
const MAX_ORGANIZATIONS = 100;

/**
 * What Clerk says about `userId`: the Organizations they belong to, with their role in each,
 * whether they may create Organizations, and their name.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses or can't be reached.
 */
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

/**
 * Makes an Organization called `name`, whose first Admin is `createdBy`, and returns its ID.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses or can't be reached.
 */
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

/**
 * Makes `userId` a Member, not an Admin, of the Organization `organizationId`, once they
 * accepted its invitation. One who is a member already stays as they are.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses or can't be reached.
 */
export async function addOrganizationMember(
  env: CloudflareBindings,
  options: { organizationId: string; userId: string },
): Promise<void> {
  try {
    await clerk(env).organizations.createOrganizationMembership({
      ...options,
      role: MEMBER_ROLE,
    });
  } catch (error) {
    if (
      isClerkAPIResponseError(error) &&
      error.errors.some((e) => e.code === "already_a_member_in_organization")
    ) {
      return;
    }
    throw clerkFailed("adding the Member", error);
  }
}

/**
 * Whether any account has the email address `email`.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses or can't be reached.
 */
export async function hasAccount(env: CloudflareBindings, email: string): Promise<boolean> {
  try {
    const users = await clerk(env).users.getUserList({ emailAddress: [email], limit: 1 });
    return users.data.length > 0;
  } catch (error) {
    throw clerkFailed("sending the invitation", error);
  }
}

/** What the Coordinator keeps on each invitation it sends, which only its Backend API reads. */
const INVITED_BY = "slashfs_invited_by";
const INVITED_BY_NAME = "slashfs_invited_by_name";

/** Clerk's refusals of an invitation that change nothing for the person invited. */
const NOTHING_TO_SEND = new Set(["already_a_member_in_organization", "duplicate_record"]);

/** The most pending invitations one account's are read for. */
const MAX_INVITATIONS = 100;

/** An Organization invitation waiting for an account. */
export type PendingInvitation = {
  /** Clerk's ID for it. */
  id: string;
  /** The Organization's ID, which is the Workspace's. */
  workspaceId: string;
  /** The Organization's name. */
  name: string;
  /**
   * The Admin who sent it through the Coordinator, with what to call them, or null for one
   * sent from Clerk's dashboard.
   */
  invitedBy: { userId: string; name: string | null } | null;
  /** When it was sent, in milliseconds since the Unix epoch. */
  invitedAt: number;
};

/**
 * Invites `email` to the Organization `organizationId` as a Member, for its Admin
 * `invitedBy`. Clerk emails the invitation. An address invited already, or that is a Member
 * already, changes nothing, and answers the same.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses otherwise or can't be
 *   reached.
 */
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

/**
 * The Organization invitations waiting for `userId`, which Clerk matches to their email
 * addresses, newest first.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses or can't be reached.
 */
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
      };
    });
  } catch (error) {
    throw clerkFailed("reading your invitations", error);
  }
}

/**
 * Ends the invitation `invitationId` to `organizationId`, for `requestingUserId`. One that is
 * gone or no longer pending counts as ended.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk refuses otherwise or can't be
 *   reached.
 */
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
