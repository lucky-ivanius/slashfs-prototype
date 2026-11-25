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
 *
 * A Workspace's Admins manage its Agents (SPEC §5.6, ADR-0018). See `lib/agent-request.ts`
 * for the body and `services/agents.ts` for what each route does:
 *
 * - `GET /v1/workspaces/:workspaceId/agents`: `{ "agents": [...] }`, in Agent ID order.
 * - `POST /v1/workspaces/:workspaceId/agents`: makes an Agent, with its Clerk API key and a
 *   grant on each Drive. 201 with `{ "agent": {...}, "apiKey": "ak_…" }`. The API key is
 *   shown only in this answer.
 * - `DELETE /v1/workspaces/:workspaceId/agents/:agentId`: removes an Agent and revokes its
 *   API key. 204.
 *
 * An Agent is `{ "agentId": "0x<16 bytes>", "workspaceId": "user_…", "name": "CI sandbox",
 * "publicKey": "0x…", "drives": [{ "driveId": "0x…", "access": "read_write" }],
 * "createdAt": 1700000000000, "lastConnectedAt": null }`, with times in milliseconds since
 * the Unix epoch. `lastConnectedAt` is to the minute.
 *
 * An Agent can't call any of these routes.
 */

import { Hono } from "hono";

import { parseAgentId, parseCreateAgent } from "../lib/agent-request.ts";
import { readJson } from "../lib/validate.ts";
import { parseCreatePersonalWorkspace, parseWorkspaceId } from "../lib/workspace-request.ts";
import { requireSignIn } from "../middleware/auth.ts";
import { createAgent, listAgents, removeAgent } from "../services/agents.ts";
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
  })
  .get("/v1/workspaces/:workspaceId/agents", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    return c.json({ agents: await listAgents(c.env, c.var.userId, workspaceId) });
  })
  .post("/v1/workspaces/:workspaceId/agents", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    const request = parseCreateAgent(await readJson(c.req));
    return c.json(await createAgent(c.env, c.var.userId, workspaceId, request), 201);
  })
  .delete("/v1/workspaces/:workspaceId/agents/:agentId", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    const agentId = parseAgentId(c.req.param("agentId"));
    await removeAgent(c.env, c.var.userId, workspaceId, agentId);
    return c.body(null, 204);
  });
