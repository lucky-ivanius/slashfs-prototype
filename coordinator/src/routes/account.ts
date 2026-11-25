/**
 * The signed-in account (SPEC §4.2, §5.8, ADR-0016, ADR-0019). See `lib/workspace-request.ts`
 * for the bodies. Every route needs a Clerk sign-in token, and answers with the account:
 * `{ "userId": "user_…", "publicKey": "0x…" | null, "devices": 1, "recoveryKeyCopied": false }`.
 *
 * - `GET /v1/account` reads it.
 * - `PUT /v1/account/key`: keeps the account's X25519 public key, sent at its first sign-in
 *   with a Master Key. The same key again changes nothing; another one is refused with
 *   `account_key_exists`.
 * - `PUT /v1/account/devices/:deviceId`: records that the Mac with this random device ID, 16
 *   bytes of 0x-prefixed hex, opened one of the account's Drives. A device already recorded
 *   changes nothing.
 * - `PUT /v1/account/recovery-key-copied`: records that the user copied their Recovery Key.
 *
 * The app reminds the user to copy their Recovery Key while `devices` is at most 1 and
 * `recoveryKeyCopied` is false.
 */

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
  // The pattern matches `/v1/account` itself too.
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
