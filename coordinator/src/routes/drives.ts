/**
 * The Drives of the signed-in user's Workspaces. See `lib/drive-request.ts` for the bodies
 * and `services/drives.ts` for what each route does. Every route needs a Clerk sign-in token.
 *
 * - `POST /v1/drives`: creates a Drive in one of the caller's Workspaces. 201 when new, 200
 *   when a retry found it made.
 * - `GET /v1/drives`: lists the Drives of the caller's Workspaces, with the caller's Clerk
 *   user ID, which the client keeps each account's Master Key under.
 * - `GET /v1/drives/:driveId`: one of those Drives.
 * - `PUT /v1/drives/:driveId/head`: moves a Drive's Head by compare-and-swap, for the
 *   device holding its Writer Lease.
 * - `PUT /v1/drives/:driveId/lease`: claims or renews the Writer Lease (SPEC §5.6), or asks
 *   its holder to hand it over. Answers `{ "status": "held" | "elsewhere" | "waiting",
 *   "handOver": bool, "expiresInMs": n, "head": … }`.
 * - `DELETE /v1/drives/:driveId/lease/:holder`: lets go of the Writer Lease. Answers
 *   `{ "status": "released" | "handed_over" | "not_held" }`.
 *
 * A Drive is `{ "workspaceId": "user_…", "driveId": "0x…", "generation": 1,
 * "wrappedKey": "0x…", "head": { txSeq, offset, length } }`, with a `null` head until its
 * first Commit.
 */

import { Hono } from "hono";

import {
  parseClaimLease,
  parseCreateDrive,
  parseDriveId,
  parseHolder,
  parseMoveHead,
} from "../lib/drive-request.ts";
import { readJson } from "../lib/validate.ts";
import { requireSignIn } from "../middleware/auth.ts";
import {
  claimLease,
  createDrive,
  getDrive,
  listDrives,
  moveHead,
  releaseLease,
} from "../services/drives.ts";
import type { AppEnv } from "../types.ts";

export const drives = new Hono<AppEnv>()
  // Sign-in comes first, so nobody learns anything about the API without it. The pattern
  // matches `/v1/drives` itself too.
  .use("/v1/drives/*", requireSignIn)
  .post("/v1/drives", async (c) => {
    const request = parseCreateDrive(await readJson(c.req));
    const { created, drive } = await createDrive(c.env, c.var.userId, request);
    return c.json(drive, created ? 201 : 200);
  })
  .get("/v1/drives", async (c) =>
    c.json({ userId: c.var.userId, drives: await listDrives(c.env, c.var.userId) }),
  )
  .get("/v1/drives/:driveId", async (c) => {
    const driveId = parseDriveId(c.req.param("driveId"));
    return c.json(await getDrive(c.env, c.var.userId, driveId));
  })
  .put("/v1/drives/:driveId/head", async (c) => {
    const driveId = parseDriveId(c.req.param("driveId"));
    const request = parseMoveHead(await readJson(c.req));
    return c.json({ head: await moveHead(c.env, c.var.userId, driveId, request) });
  })
  .put("/v1/drives/:driveId/lease", async (c) => {
    const driveId = parseDriveId(c.req.param("driveId"));
    const request = parseClaimLease(await readJson(c.req));
    return c.json(await claimLease(c.env, c.var.userId, driveId, request));
  })
  .delete("/v1/drives/:driveId/lease/:holder", async (c) => {
    const driveId = parseDriveId(c.req.param("driveId"));
    const holder = parseHolder(c.req.param("holder"));
    return c.json({ status: await releaseLease(c.env, c.var.userId, driveId, holder) });
  });
