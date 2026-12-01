import { Hono } from "hono";

import { parseCommitRequest } from "../lib/commit-request.ts";
import { readJson } from "../lib/validate.ts";
import { requireCaller } from "../middleware/auth.ts";
import { submitCommit } from "../services/submit-commit.ts";
import type { AppEnv } from "../types.ts";

export const commits = new Hono<AppEnv>().post("/v1/commits", requireCaller, async (c) => {
  const request = parseCommitRequest(await readJson(c.req));
  return c.json(await submitCommit(c.env, c.var.caller, request));
});
