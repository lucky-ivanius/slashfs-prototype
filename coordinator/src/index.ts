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
