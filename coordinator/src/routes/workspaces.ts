/**
 * The Workspaces the signed-in account can reach (SPEC §4.2, ADR-0016). See
 * `lib/workspace-request.ts` for the body and `services/workspaces.ts` for what each route
 * does. Every route needs a Clerk sign-in token.
 *
 * - `GET /v1/workspaces`: `{ "userId": "user_…", "canCreateWorkspaces": true,
 *   "workspaces": [...] }`, the Workspaces that are set up, the personal one first.
 *   `canCreateWorkspaces` is whether Clerk lets the caller make shared ones.
 * - `PUT /v1/workspaces/personal`: sets up the caller's personal Workspace with its
 *   Workspace Key wrapped under their Master Key. 201 when new, 200 when a retry found it
 *   set up.
 * - `POST /v1/workspaces`: makes a shared Workspace, a Clerk Organization whose first Admin
 *   is the caller. 201 with `{ "workspaceId": "org_…", "name": "Acme" }`. It is not listed
 *   until it is set up. 403 `workspaces_off` while Clerk lets the caller make none.
 * - `PUT /v1/workspaces/:workspaceId`: sets up a shared Workspace, for its Admin, with the
 *   Workspace Key sealed to their own public key. 201 when new, 200 when a retry found it
 *   set up.
 * - `POST /v1/workspaces/:workspaceId/invitations`: invites an email address, for an Admin
 *   (ADR-0022). 204 whether or not an account has it. See `routes/invitations.ts`.
 * - `PUT /v1/workspaces/:workspaceId/members/:userId/key`: keeps the Workspace Key sealed to a
 *   Member who joined, for an Admin, unless an Admin's app sealed it to them first. 204. 404
 *   `member_not_found` for an account Clerk doesn't count as a Member.
 * - `POST /v1/workspaces/:workspaceId/generations`: keeps the next generation of a shared
 *   Workspace's Workspace Key, for any of its Members, once a Member was removed
 *   (ADR-0017). Answers with the Workspace. 409 `old_generation` if another app made it
 *   first, 409 `members_changed` if it isn't sealed to exactly the Workspace's Members.
 *
 * A personal Workspace is `{ "workspaceId": "user_…", "personal": true, "name": null,
 * "admin": true, "generation": 1, "wrappedKey": "0x…" }`. A shared one is `{ "workspaceId":
 * "org_…", "personal": false, "name": "Acme", "admin": false, "generation": 1, "sealedKey":
 * "0x…" }`, whose `sealedKey` is null until an Admin seals the Workspace Key to the caller.
 * Both also have `previousKeys`, each earlier Workspace Key encrypted under the one after it,
 * and `needsGeneration`. While that is true, a shared one lists `members`, the `userId` and
 * `publicKey` of each Member the next Workspace Key is to be sealed to. A shared one listed for
 * an Admin has `newMembers`, the same for each Member waiting for the Workspace Key, empty
 * while it needs a new generation.
 * Who is a Member, and who is an Admin, comes from Clerk (ADR-0016). A Member who isn't an
 * Admin is refused with 403 `not_admin` where only Admins may act.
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
  // The pattern matches `/v1/workspaces` itself too.
  .use("/v1/workspaces/*", requireSignIn)
  .get("/v1/workspaces", async (c) =>
    c.json({ userId: c.var.userId, ...(await listWorkspaces(c.env, c.var.userId)) }),
  )
  .post("/v1/workspaces", async (c) => {
    const { name } = parseCreateSharedWorkspace(await readJson(c.req));
    return c.json(await createSharedWorkspace(c.env, c.var.userId, name), 201);
  })
  // Registered before `:workspaceId`, which would match `personal` too.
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
