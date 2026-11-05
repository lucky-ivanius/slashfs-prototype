/**
 * The Relayer Worker (SPEC §4.2). It checks sign-in and quota and pays for 0G transactions.
 * It never sees Drive content or unwrapped keys.
 *
 * Layout:
 * - `routes/`: one Hono sub-app per resource, mounted here.
 * - `middleware/`: request checks shared by routes (Clerk sign-in).
 * - `services/`: what a route does once the request is checked.
 * - `durable-objects/`: the Durable Object classes, exported below for wrangler.jsonc.
 * - `lib/`: 0G chain access, request parsing and errors.
 *
 * Routes:
 * - `GET /health`: liveness and the configured 0G network.
 * - `POST /v1/commits`: pays for one Commit's Packs. Needs a Clerk sign-in token.
 *
 * Errors are JSON: `{ "error": "<code>", "message": "<sentence>", ...details }`.
 */

import { Hono } from "hono";
import { methodNotAllowed } from "hono/method-not-allowed";

import { RelayerError } from "./lib/errors.ts";
import { commits } from "./routes/commits.ts";
import { health } from "./routes/health.ts";
import type { AppEnv } from "./types.ts";

export { SponsorWallet } from "./durable-objects/sponsor-wallet.ts";
export { UserQuota } from "./durable-objects/user-quota.ts";

const app = new Hono<AppEnv>();

app.use(methodNotAllowed({ app }));

app.route("/", health);
app.route("/", commits);

app.onError((error, c) => {
  if (error instanceof RelayerError) {
    return c.json(error.toJSON(), error.status);
  }
  console.error("unhandled error", error);
  return c.json({ error: "internal", message: "the Relayer hit an unexpected error" }, 500);
});

export default app;
