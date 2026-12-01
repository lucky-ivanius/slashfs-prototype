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
