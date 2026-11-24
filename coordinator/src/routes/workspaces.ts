/**
 * The Workspaces the signed-in account can reach (SPEC §4.2, ADR-0016). See
 * `lib/workspace-request.ts` for the body and `services/workspaces.ts` for what each route
 * does. Every route needs a Clerk sign-in token.
 *
 * - `GET /v1/workspaces`: `{ "userId": "user_…", "workspaces": [...] }`, the Workspaces that
 *   are set up.
 * - `PUT /v1/workspaces/personal`: sets up the caller's personal Workspace with its
 *   Workspace Key wrapped under their Master Key. 201 when new, 200 when a retry found it
 *   set up.
 *
 * A Workspace is `{ "workspaceId": "user_…", "personal": true, "generation": 1,
 * "wrappedKey": "0x…" }`.
 */

import { Hono } from "hono";

import { readJson } from "../lib/validate.ts";
import { parseCreatePersonalWorkspace } from "../lib/workspace-request.ts";
import { requireSignIn } from "../middleware/auth.ts";
import { createPersonalWorkspace, listWorkspaces } from "../services/workspaces.ts";
import type { AppEnv } from "../types.ts";

export const workspaces = new Hono<AppEnv>()
  // The pattern matches `/v1/workspaces` itself too.
  .use("/v1/workspaces/*", requireSignIn)
  .get("/v1/workspaces", async (c) =>
    c.json({ userId: c.var.userId, workspaces: await listWorkspaces(c.env, c.var.userId) }),
  )
  .put("/v1/workspaces/personal", async (c) => {
    const { wrappedKey } = parseCreatePersonalWorkspace(await readJson(c.req));
    const { created, workspace } = await createPersonalWorkspace(c.env, c.var.userId, wrappedKey);
    return c.json(workspace, created ? 201 : 200);
  });
