/**
 * The Coordinator Worker (SPEC §4.2). It checks sign-in, counts uploaded bytes and pays for 0G transactions.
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
 * - `POST /v1/commits`: pays for one Commit's Packs, to a Drive the caller owns.
 * - `/v1/drives`: creates and lists the caller's Drives, moves their Heads, and claims,
 *   renews and releases their Writer Leases.
 *
 * Every route but `/health` needs a Clerk sign-in token.
 *
 * Errors are JSON: `{ "error": "<code>", "message": "<sentence>", ...details }`.
 */

import { Hono } from "hono";
import { methodNotAllowed } from "hono/method-not-allowed";

import { CoordinatorError } from "./lib/errors.ts";
import { commits } from "./routes/commits.ts";
import { drives } from "./routes/drives.ts";
import { health } from "./routes/health.ts";
import type { AppEnv } from "./types.ts";

export { DriveState } from "./durable-objects/drive-state.ts";
export { SponsorWallet } from "./durable-objects/sponsor-wallet.ts";
export { UserDrives } from "./durable-objects/user-drives.ts";
export { UserQuota } from "./durable-objects/user-quota.ts";

const app = new Hono<AppEnv>();

app.use(methodNotAllowed({ app }));

app.route("/", health);
app.route("/", commits);
app.route("/", drives);

app.onError((error, c) => {
  if (error instanceof CoordinatorError) {
    return c.json(error.toJSON(), error.status);
  }
  console.error("unhandled error", error);
  return c.json({ error: "internal", message: "the Coordinator hit an unexpected error" }, 500);
});

export default app;
