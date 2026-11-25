/**
 * Clerk API keys, which Agents sign in with (SPEC §4.2, ADR-0018), through Clerk's Backend
 * API.
 *
 * Each Agent's key names the Workspace as its subject: the Clerk user for a personal
 * Workspace, the Organization for a shared one. Its claims name the Agent and its Workspace
 * ({@link AgentClaim}). Clerk lets users make their own API keys through its Frontend API,
 * so a key without the claim is not an Agent's, and the Coordinator also checks that the key
 * is the one it made for the Agent the claim names.
 */

import { createClerkClient } from "@clerk/backend";
import { isClerkAPIResponseError } from "@clerk/backend/errors";

import { CoordinatorError, errorMessage } from "./errors.ts";

/** The claims the Coordinator puts on every Agent's API key. Clerk keeps the keys as given. */
export type AgentClaim = { workspaceId: string; agentId: string };

const AGENT_CLAIM = "slashfs_agent_id";
const WORKSPACE_CLAIM = "slashfs_workspace_id";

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
