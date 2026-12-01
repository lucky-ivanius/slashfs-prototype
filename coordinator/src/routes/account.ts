import { Hono } from "hono";

import { readJson } from "../lib/validate.ts";
import { parseDeviceId, parseSetPublicKey } from "../lib/workspace-request.ts";
import { requireSignIn } from "../middleware/auth.ts";
import {
  getAccount,
  markRecoveryKeyCopied,
  recordDevice,
  setPublicKey,
} from "../services/account.ts";
import type { AppEnv } from "../types.ts";

export const account = new Hono<AppEnv>()
  .use("/v1/account/*", requireSignIn)
  .get("/v1/account", async (c) => c.json(await getAccount(c.env, c.var.userId)))
  .put("/v1/account/key", async (c) => {
    const { publicKey } = parseSetPublicKey(await readJson(c.req));
    return c.json(await setPublicKey(c.env, c.var.userId, publicKey));
  })
  .put("/v1/account/devices/:deviceId", async (c) => {
    const deviceId = parseDeviceId(c.req.param("deviceId"));
    return c.json(await recordDevice(c.env, c.var.userId, deviceId));
  })
  .put("/v1/account/recovery-key-copied", async (c) =>
    c.json(await markRecoveryKeyCopied(c.env, c.var.userId)),
  );
