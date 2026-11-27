/**
 * The invitations to shared Workspaces sent to the signed-in account (SPEC §4.2, ADR-0022).
 * See `services/invitations.ts` for what each route does. Every route needs a Clerk sign-in
 * token; an Agent can't call them. An Admin sends one with `POST
 * /v1/workspaces/:workspaceId/invitations` (`routes/workspaces.ts`).
 *
 * - `GET /v1/invitations`: `{ "invitations": [...] }`, those Clerk matched to the caller's
 *   email addresses, to Workspaces they aren't a Member of, in Workspace ID order.
 * - `POST /v1/invitations/:workspaceId/accept`: makes the caller a Member, who then waits for
 *   an Admin's app to seal the Workspace Key to them. 204. 404 `invitation_not_found`, 409
 *   `account_not_set_up` before the caller has a public key.
 * - `DELETE /v1/invitations/:workspaceId`: declines it, which ends it in Clerk. 204, also
 *   when there was none.
 *
 * An invitation is `{ "workspaceId": "org_…", "name": "Acme", "invitedBy": { "userId":
 * "user_…", "name": "Alice Admin" }, "invitedAt": 1700000000000 }`, with `invitedAt` in
 * milliseconds since the Unix epoch. `invitedBy.name` is the Admin's email address when
 * Clerk has no name for them, and `invitedBy` is null for an invitation sent from Clerk's
 * dashboard. Nothing else of the Workspace shows before the caller accepts.
 */

import { Hono } from "hono";

import { parseWorkspaceId } from "../lib/workspace-request.ts";
import { requireSignIn } from "../middleware/auth.ts";
import { acceptInvitation, declineInvitation, listInvitations } from "../services/invitations.ts";
import type { AppEnv } from "../types.ts";

export const invitations = new Hono<AppEnv>()
  // The pattern matches `/v1/invitations` itself too.
  .use("/v1/invitations/*", requireSignIn)
  .get("/v1/invitations", async (c) =>
    c.json({ invitations: await listInvitations(c.env, c.var.userId) }),
  )
  .post("/v1/invitations/:workspaceId/accept", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    await acceptInvitation(c.env, c.var.userId, workspaceId);
    return c.body(null, 204);
  })
  .delete("/v1/invitations/:workspaceId", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    await declineInvitation(c.env, c.var.userId, workspaceId);
    return c.body(null, 204);
  });
