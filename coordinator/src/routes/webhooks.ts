/**
 * Clerk's webhooks (SPEC §4.2, ADR-0016). Clerk signs each one with Standard Webhooks, through
 * Svix, under the endpoint's signing secret, `CLERK_WEBHOOK_SIGNING_SECRET`. Nobody signs in.
 *
 * - `POST /v1/webhooks/clerk`: 204 once taken. A webhook whose signature doesn't check, or
 *   that was sent more than 5 minutes either side of now, is refused with 400 `bad_webhook`.
 *   One taken already, by its `svix-id`, is refused with 409 `webhook_replayed`. Either way
 *   nothing changes.
 *
 * Two events do something. `organizationMembership.deleted` removes the Member it names from
 * the Workspace that is the Organization (`services/removal.ts`).
 * `organizationMembership.created`, sent once someone accepts an invitation or is added in
 * Clerk's dashboard, lets them reach the Workspace at once and records them as waiting for its
 * Workspace Key (`services/invitations.ts`, ADR-0022). Every other event is taken and ignored,
 * so Clerk doesn't send it again.
 */

import { verifyWebhook } from "@clerk/backend/webhooks";
import { Hono } from "hono";

import { CoordinatorError } from "../lib/errors.ts";
import { isObject } from "../lib/validate.ts";
import { memberJoined } from "../services/invitations.ts";
import { removeMember } from "../services/removal.ts";
import type { AppEnv } from "../types.ts";

/** The event Clerk sends when an account leaves an Organization. */
const MEMBERSHIP_DELETED = "organizationMembership.deleted";

/** The event Clerk sends when an account joins an Organization. */
const MEMBERSHIP_CREATED = "organizationMembership.created";

export const webhooks = new Hono<AppEnv>().post("/v1/webhooks/clerk", async (c) => {
  let event: { type: string; data: unknown };
  try {
    event = await verifyWebhook(c.req.raw, {
      signingSecret: c.env.CLERK_WEBHOOK_SIGNING_SECRET,
    });
  } catch {
    throw new CoordinatorError(
      400,
      "bad_webhook",
      "this webhook isn't one Clerk signed in the last 5 minutes; nothing was changed",
    );
  }
  if (event.type !== MEMBERSHIP_DELETED && event.type !== MEMBERSHIP_CREATED) {
    return c.body(null, 204);
  }
  const member = namedMember(event.data);
  // The signature covers the ID, and the check above fails without one.
  const messageId = c.req.header("svix-id");
  if (messageId === undefined) {
    throw new CoordinatorError(400, "bad_webhook", "the webhook has no ID; nothing was changed");
  }
  const workspace = c.env.WORKSPACE_STATE.getByName(member.workspaceId);
  if (!(await workspace.claimWebhook(messageId, Date.now()))) {
    throw new CoordinatorError(
      409,
      "webhook_replayed",
      "this webhook was taken already; nothing was changed",
    );
  }
  try {
    await (event.type === MEMBERSHIP_DELETED ? removeMember : memberJoined)(
      c.env,
      member.workspaceId,
      member.userId,
    );
  } catch (error) {
    // So Clerk's retry finishes it.
    await workspace.releaseWebhook(messageId);
    throw error;
  }
  return c.body(null, 204);
});

/**
 * The Organization and the user an `organizationMembership` event names.
 *
 * @throws {CoordinatorError} 400 `bad_webhook` if it names neither.
 */
function namedMember(data: unknown): { workspaceId: string; userId: string } {
  const organization = isObject(data) ? data.organization : undefined;
  const user = isObject(data) ? data.public_user_data : undefined;
  const workspaceId = isObject(organization) ? organization.id : undefined;
  const userId = isObject(user) ? user.user_id : undefined;
  if (typeof workspaceId !== "string" || typeof userId !== "string") {
    throw new CoordinatorError(
      400,
      "bad_webhook",
      "the webhook names no Organization or user; nothing was changed",
    );
  }
  return { workspaceId, userId };
}
