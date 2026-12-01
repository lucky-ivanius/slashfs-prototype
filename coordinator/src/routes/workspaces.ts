import { Hono } from "hono";

import { parseAgentId, parseCreateAgent } from "../lib/agent-request.ts";
import { readJson } from "../lib/validate.ts";
import {
  parseCreatePersonalWorkspace,
  parseCreateSharedWorkspace,
  parseInvite,
  parseNewWorkspaceGeneration,
  parseSealForMember,
  parseSetUpSharedWorkspace,
  parseUserId,
  parseWorkspaceId,
} from "../lib/workspace-request.ts";
import { requireSignIn } from "../middleware/auth.ts";
import { createAgent, listAgents, removeAgent } from "../services/agents.ts";
import { invite } from "../services/invitations.ts";
import {
  addWorkspaceGeneration,
  createPersonalWorkspace,
  createSharedWorkspace,
  listWorkspaces,
  sealForMember,
  setUpSharedWorkspace,
} from "../services/workspaces.ts";
import type { AppEnv } from "../types.ts";

export const workspaces = new Hono<AppEnv>()
  .use("/v1/workspaces/*", requireSignIn)
  .get("/v1/workspaces", async (c) =>
    c.json({ userId: c.var.userId, ...(await listWorkspaces(c.env, c.var.userId)) }),
  )
  .post("/v1/workspaces", async (c) => {
    const { name } = parseCreateSharedWorkspace(await readJson(c.req));
    return c.json(await createSharedWorkspace(c.env, c.var.userId, name), 201);
  })
  .put("/v1/workspaces/personal", async (c) => {
    const { wrappedKey } = parseCreatePersonalWorkspace(await readJson(c.req));
    const { created, workspace } = await createPersonalWorkspace(c.env, c.var.userId, wrappedKey);
    return c.json(workspace, created ? 201 : 200);
  })
  .put("/v1/workspaces/:workspaceId", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    const { sealedKey } = parseSetUpSharedWorkspace(await readJson(c.req));
    const { created, workspace } = await setUpSharedWorkspace(
      c.env,
      c.var.userId,
      workspaceId,
      sealedKey,
    );
    return c.json(workspace, created ? 201 : 200);
  })
  .post("/v1/workspaces/:workspaceId/invitations", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    const { email } = parseInvite(await readJson(c.req));
    await invite(c.env, c.var.userId, workspaceId, email);
    return c.body(null, 204);
  })
  .put("/v1/workspaces/:workspaceId/members/:userId/key", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    const memberId = parseUserId(c.req.param("userId"));
    const request = parseSealForMember(await readJson(c.req));
    await sealForMember(c.env, c.var.userId, workspaceId, { memberId, ...request });
    return c.body(null, 204);
  })
  .post("/v1/workspaces/:workspaceId/generations", async (c) => {
    const workspaceId = parseWorkspaceId(c.req.param("workspaceId"));
    const next = parseNewWorkspaceGeneration(await readJson(c.req));
    return c.json(await addWorkspaceGeneration(c.env, c.var.userId, workspaceId, next));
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
