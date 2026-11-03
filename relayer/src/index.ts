/**
 * The Relayer Worker (SPEC §4.2). It checks sign-in and quota and pays for 0G transactions.
 * It never sees Drive content or unwrapped keys.
 *
 * `CloudflareBindings` is generated from wrangler.jsonc by `vp run cf-typegen`.
 */

import { Hono } from "hono";
import { methodNotAllowed } from "hono/method-not-allowed";

const app = new Hono<{ Bindings: CloudflareBindings }>();

app.use(methodNotAllowed({ app }));

app.get("/health", (c) => c.json({ status: "ok", network: c.env.ZG_NETWORK }));

export default app;
