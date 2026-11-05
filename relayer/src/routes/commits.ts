/**
 * `POST /v1/commits`: pays for one Commit's Packs. See `lib/commit-request.ts` for the body
 * and `services/submit-commit.ts` for the response. Needs a Clerk sign-in token.
 */

import { Hono } from "hono";

import { parseCommitRequest } from "../lib/commit-request.ts";
import { RelayerError } from "../lib/errors.ts";
import { requireSignIn } from "../middleware/auth.ts";
import { submitCommit } from "../services/submit-commit.ts";
import type { AppEnv } from "../types.ts";

// Sign-in comes first, so nobody learns anything about the API without it.
export const commits = new Hono<AppEnv>().post("/v1/commits", requireSignIn, async (c) => {
  let body: unknown;
  try {
    body = await c.req.json();
  } catch {
    throw new RelayerError(400, "bad_request", "the body must be JSON");
  }
  const request = parseCommitRequest(body);
  return c.json(await submitCommit(c.env, c.var.userId, request));
});
