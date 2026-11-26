/**
 * Clerk's webhooks (SPEC §4.2, ADR-0016). Clerk signs each one with Standard Webhooks, through
 * Svix, under the endpoint's signing secret, `CLERK_WEBHOOK_SIGNING_SECRET`. Nobody signs in.
 *
 * - `POST /v1/webhooks/clerk`: 204 once taken. A webhook whose signature doesn't check, or
 *   that was sent more than 5 minutes either side of now, is refused with 400 `bad_webhook`.
 *   One taken already, by its `svix-id`, is refused with 409 `webhook_replayed`. Either way
 *   nothing changes.
 *
 * Only `organizationMembership.deleted` does anything: the Member it names is removed from
 * the Workspace that is the Organization (`services/removal.ts`). Every other event is taken
 * and ignored, so Clerk doesn't send it again.
 */

import { verifyWebhook } from "@clerk/backend/webhooks";
import { Hono } from "hono";

import { CoordinatorError } from "../lib/errors.ts";
import { isObject } from "../lib/validate.ts";
import { removeMember } from "../services/removal.ts";
import type { AppEnv } from "../types.ts";

/** The event Clerk sends when an account leaves an Organization. */
const MEMBERSHIP_DELETED = "organizationMembership.deleted";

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
  if (event.type !== MEMBERSHIP_DELETED) {
    return c.body(null, 204);
  }
  const removed = removedMember(event.data);
  // The signature covers the ID, and the check above fails without one.
  const messageId = c.req.header("svix-id");
  if (messageId === undefined) {
    throw new CoordinatorError(400, "bad_webhook", "the webhook has no ID; nothing was changed");
  }
  const workspace = c.env.WORKSPACE_STATE.getByName(removed.workspaceId);
  if (!(await workspace.claimWebhook(messageId, Date.now()))) {
    throw new CoordinatorError(
      409,
      "webhook_replayed",
      "this webhook was taken already; nothing was changed",
    );
  }
  try {
    await removeMember(c.env, removed.workspaceId, removed.userId);
  } catch (error) {
    // So Clerk's retry finishes the removal.
    await workspace.releaseWebhook(messageId);
    throw error;
  }
  return c.body(null, 204);
});

/**
 * The Organization and the user an `organizationMembership.deleted` event names.
 *
 * @throws {CoordinatorError} 400 `bad_webhook` if it names neither.
 */
function removedMember(data: unknown): { workspaceId: string; userId: string } {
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
