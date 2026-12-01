import { Hono } from "hono";

import { parseWorkspaceId } from "../lib/workspace-request.ts";
import { requireSignIn } from "../middleware/auth.ts";
import { declineInvitation, listInvitations } from "../services/invitations.ts";
import type { AppEnv } from "../types.ts";

export const invitations = new Hono<AppEnv>()
  .use("/v1/invitations/*", requireSignIn)
  .get("/v1/invitations", async (c) =>
    c.json({ invitations: await listInvitations(c.env, c.var.userId) }),
  )
  .delete("/v1/invitations/:workspaceId", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    await declineInvitation(c.env, c.var.userId, workspaceId);
    return c.body(null, 204);
  });
