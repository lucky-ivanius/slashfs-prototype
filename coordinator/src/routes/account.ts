/**
 * The signed-in account's public key (SPEC §4.2, ADR-0016). See `lib/workspace-request.ts`
 * for the body. Every route needs a Clerk sign-in token.
 *
 * - `GET /v1/account`: `{ "userId": "user_…", "publicKey": "0x…" | null }`.
 * - `PUT /v1/account/key`: keeps the account's X25519 public key, sent at its first sign-in
 *   with a Master Key, and answers like `GET /v1/account`. The same key again changes
 *   nothing; another one is refused with `account_key_exists`.
 */

import { Hono } from "hono";

import { readJson } from "../lib/validate.ts";
import { parseSetPublicKey } from "../lib/workspace-request.ts";
import { requireSignIn } from "../middleware/auth.ts";
import { getAccount, setPublicKey } from "../services/account.ts";
import type { AppEnv } from "../types.ts";

export const account = new Hono<AppEnv>()
  // The pattern matches `/v1/account` itself too.
  .use("/v1/account/*", requireSignIn)
  .get("/v1/account", async (c) => c.json(await getAccount(c.env, c.var.userId)))
  .put("/v1/account/key", async (c) => {
    const { publicKey } = parseSetPublicKey(await readJson(c.req));
    return c.json(await setPublicKey(c.env, c.var.userId, publicKey));
  });
