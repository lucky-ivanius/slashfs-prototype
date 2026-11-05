/**
 * The Relayer Worker (SPEC §4.2). It checks sign-in and quota and pays for 0G transactions.
 * It never sees Drive content or unwrapped keys.
 *
 * `CloudflareBindings` is generated from wrangler.jsonc by `vp run cf-typegen`.
 *
 * Routes:
 * - `GET /health`: liveness and the configured 0G network.
 * - `POST /v1/commits`: pays for one Commit's Packs (see `commit-request.ts` for the body
 *   and `submit-commit.ts` for the response). Needs a Clerk sign-in token.
 *
 * Errors are JSON: `{ "error": "<code>", "message": "<sentence>", ...details }`.
 */

import { Hono } from "hono";
import { methodNotAllowed } from "hono/method-not-allowed";

import { signedInUser } from "./auth.ts";
import { parseCommitRequest } from "./commit-request.ts";
import { RelayerError } from "./errors.ts";
import { submitCommit } from "./submit-commit.ts";

export { SponsorWallet } from "./sponsor-wallet.ts";
export { UserQuota } from "./user-quota.ts";

const app = new Hono<{ Bindings: CloudflareBindings }>();

app.use(methodNotAllowed({ app }));

app.get("/health", (c) => c.json({ status: "ok", network: c.env.ZG_NETWORK }));

app.post("/v1/commits", async (c) => {
  // Sign-in comes first, so nobody learns anything about the API without it.
  const userId = await signedInUser(c.req.header("authorization"), c.env);
  let body: unknown;
  try {
    body = await c.req.json();
  } catch {
    throw new RelayerError(400, "bad_request", "the body must be JSON");
  }
  const request = parseCommitRequest(body);
  return c.json(await submitCommit(c.env, userId, request));
});

app.onError((error, c) => {
  if (error instanceof RelayerError) {
    return c.json(error.toJSON(), error.status);
  }
  console.error("unhandled error", error);
  return c.json({ error: "internal", message: "the Relayer hit an unexpected error" }, 500);
});

export default app;
