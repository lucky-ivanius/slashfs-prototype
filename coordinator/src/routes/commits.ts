/**
 * `POST /v1/commits`: pays for one Commit's Packs, to a Drive in one of the caller's
 * Workspaces, or one a read-write Agent was made for. See `lib/commit-request.ts` for the
 * body and `services/submit-commit.ts` for the response. Needs a Clerk sign-in token or an
 * Agent's API key.
 */

import { Hono } from "hono";

import { parseCommitRequest } from "../lib/commit-request.ts";
import { readJson } from "../lib/validate.ts";
import { requireCaller } from "../middleware/auth.ts";
import { submitCommit } from "../services/submit-commit.ts";
import type { AppEnv } from "../types.ts";

// Sign-in comes first, so nobody learns anything about the API without it.
export const commits = new Hono<AppEnv>().post("/v1/commits", requireCaller, async (c) => {
  const request = parseCommitRequest(await readJson(c.req));
  return c.json(await submitCommit(c.env, c.var.caller, request));
});
