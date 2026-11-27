/**
 * The Coordinator Worker (SPEC §4.2). It checks sign-in, counts uploaded bytes and pays for
 * 0G transactions. It never sees Drive content or unwrapped keys.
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
 * - `POST /v1/commits`: pays for one Commit's Packs, to a Drive in one of the caller's
 *   Workspaces.
 * - `/v1/account`: the caller's X25519 public key, kept at their first sign-in, the devices
 *   that have opened their Drives, and whether they copied their Recovery Key.
 * - `/v1/workspaces`: lists the caller's Workspaces, sets up their personal one, makes
 *   shared ones, which are Clerk Organizations, and lets a Workspace's Admins invite
 *   Members, seal the Workspace Key to those who joined, and make, list and remove its
 *   Agents. Once a Member is removed, a remaining
 *   Member's app stores the Workspace Key's next generation there.
 * - `/v1/invitations`: the invitations to shared Workspaces sent to the caller's verified
 *   email addresses, which they accept or decline (ADR-0022).
 * - `/v1/drives`: creates and lists the Drives of the caller's Workspaces, moves their
 *   Heads by compare-and-swap, and pushes each move over Live Sync WebSockets.
 *
 * - `POST /v1/webhooks/clerk`: Clerk's webhooks, signed with the endpoint's signing secret.
 *   A Member removed in Clerk loses access at once (ADR-0017).
 *
 * Every route but `/health` and the webhooks needs a Clerk sign-in token. The Drive and Commit routes also
 * take an Agent's Clerk API key (ADR-0018).
 *
 * Errors are JSON: `{ "error": "<code>", "message": "<sentence>", ...details }`.
 */

import { Hono } from "hono";
import { methodNotAllowed } from "hono/method-not-allowed";

import { CoordinatorError } from "./lib/errors.ts";
import { account } from "./routes/account.ts";
import { commits } from "./routes/commits.ts";
import { drives } from "./routes/drives.ts";
import { health } from "./routes/health.ts";
import { invitations } from "./routes/invitations.ts";
import { webhooks } from "./routes/webhooks.ts";
import { workspaces } from "./routes/workspaces.ts";
import type { AppEnv } from "./types.ts";

export { AccountState } from "./durable-objects/account-state.ts";
export { AgentKey } from "./durable-objects/agent-key.ts";
export { DriveState } from "./durable-objects/drive-state.ts";
export { InvitationBox } from "./durable-objects/invitation-box.ts";
export { MembershipCache } from "./durable-objects/membership-cache.ts";
export { SponsorWallet } from "./durable-objects/sponsor-wallet.ts";
export { UserUsage } from "./durable-objects/user-usage.ts";
export { WorkspaceState } from "./durable-objects/workspace-state.ts";

const app = new Hono<AppEnv>();

app.use(methodNotAllowed({ app }));

app.route("/", health);
app.route("/", commits);
app.route("/", account);
app.route("/", workspaces);
app.route("/", invitations);
app.route("/", drives);
app.route("/", webhooks);

app.onError((error, c) => {
  if (error instanceof CoordinatorError) {
    return c.json(error.toJSON(), error.status);
  }
  console.error("unhandled error", error);
  return c.json({ error: "internal", message: "the Coordinator hit an unexpected error" }, 500);
});

export default app;
