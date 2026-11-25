/**
 * The Drives of the signed-in user's Workspaces, or of an Agent. See `lib/drive-request.ts`
 * for the bodies and `services/drives.ts` for what each route does. Every route needs a
 * Clerk sign-in token or an Agent's API key (ADR-0018); only a person creates a Drive.
 *
 * - `POST /v1/drives`: creates a Drive in one of the caller's Workspaces. 201 when new, 200
 *   when a retry found it made.
 * - `GET /v1/drives`: lists the Drives of the caller's Workspaces, with the caller's Clerk
 *   user ID, which the client keeps each account's Master Key under. An Agent gets the
 *   Drives it was made for, with its Agent ID.
 * - `GET /v1/drives/:driveId`: one of those Drives.
 * - `PUT /v1/drives/:driveId/head`: moves a Drive's Head by compare-and-swap. Several
 *   writers may Commit to one Drive (ADR-0014). A read-only Agent is refused with
 *   `read_only`, and a Commit sealed with an older Drive Key Generation with
 *   `old_generation`.
 * - `POST /v1/drives/:driveId/generations`: stores the Drive's next Drive Key Generation,
 *   which a Member's app makes once someone lost access to the Drive (ADR-0017). Only a
 *   person calls it. Answers with the Drive.
 * - `GET /v1/drives/:driveId/live`: Live Sync, a WebSocket on which the Drive's Durable
 *   Object pushes every Head move (SPEC §5.6). See `durable-objects/drive-state.ts` for the
 *   messages. 426 without `Upgrade: websocket`.
 *
 * A Drive is `{ "workspaceId": "user_…", "driveId": "0x…", "generation": 1,
 * "wrappedKey": "0x…", "previousKeys": ["0x…"], "needsGeneration": false, "agents": [],
 * "head": { txSeq, offset, length } }`, with a `null` head until its first Commit.
 * `previousKeys` holds each earlier Drive Key under the one after it, and `agents` lists
 * `{ "agentId", "publicKey" }` of each Agent the next generation is to be sealed to, while
 * `needsGeneration`. An Agent sees `{ "workspaceId", "driveId", "access": "read_write" |
 * "read_only", "generation", "sealedKey": "0x…", "previousKeys", "head" }`, with its Drive
 * Key sealed to it.
 */

import { Hono } from "hono";

import {
  parseCreateDrive,
  parseDriveId,
  parseMoveHead,
  parseNewGeneration,
} from "../lib/drive-request.ts";
import { readJson } from "../lib/validate.ts";
import { CoordinatorError } from "../lib/errors.ts";
import { requireCaller } from "../middleware/auth.ts";
import {
  addGeneration,
  createDrive,
  getDrive,
  listDrives,
  moveHead,
  openLiveSync,
} from "../services/drives.ts";
import type { AppEnv } from "../types.ts";

export const drives = new Hono<AppEnv>()
  // Sign-in comes first, so nobody learns anything about the API without it. The pattern
  // matches `/v1/drives` itself too.
  .use("/v1/drives/*", requireCaller)
  .post("/v1/drives", async (c) => {
    const { caller } = c.var;
    if (caller.kind === "agent") {
      throw new CoordinatorError(403, "not_for_agents", "an Agent can't make this call");
    }
    const request = parseCreateDrive(await readJson(c.req));
    const { created, drive } = await createDrive(c.env, caller.userId, request);
    return c.json(drive, created ? 201 : 200);
  })
  .get("/v1/drives", async (c) => {
    const { caller } = c.var;
    const drives = await listDrives(c.env, caller);
    return c.json(
      caller.kind === "agent"
        ? { agentId: caller.agentId, drives }
        : { userId: caller.userId, drives },
    );
  })
  .get("/v1/drives/:driveId", async (c) => {
    const driveId = parseDriveId(c.req.param("driveId"));
    return c.json(await getDrive(c.env, c.var.caller, driveId));
  })
  .put("/v1/drives/:driveId/head", async (c) => {
    const driveId = parseDriveId(c.req.param("driveId"));
    const request = parseMoveHead(await readJson(c.req));
    return c.json({ head: await moveHead(c.env, c.var.caller, driveId, request) });
  })
  .post("/v1/drives/:driveId/generations", async (c) => {
    const { caller } = c.var;
    if (caller.kind === "agent") {
      throw new CoordinatorError(403, "not_for_agents", "an Agent can't make this call");
    }
    const driveId = parseDriveId(c.req.param("driveId"));
    const next = parseNewGeneration(await readJson(c.req));
    return c.json(await addGeneration(c.env, caller.userId, driveId, next));
  })
  .get("/v1/drives/:driveId/live", async (c) => {
    const driveId = parseDriveId(c.req.param("driveId"));
    return openLiveSync(c.env, c.var.caller, driveId, c.req.raw);
  });
