import { Hono } from "hono";

import type { AppEnv } from "../types.ts";

export const health = new Hono<AppEnv>().get("/health", (c) =>
  c.json({ status: "ok", network: c.env.ZG_NETWORK }),
);
