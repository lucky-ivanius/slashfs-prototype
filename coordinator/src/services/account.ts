/** An account's public key (SPEC §4.2, ADR-0016), kept in its {@link AccountState}. */

import type { Hex } from "viem";

import { CoordinatorError } from "../lib/errors.ts";

/** An account as the signed-in user sees it. */
export type Account = { userId: string; publicKey: Hex | null };

export async function getAccount(env: CloudflareBindings, userId: string): Promise<Account> {
  return { userId, publicKey: await env.ACCOUNT_STATE.getByName(userId).publicKey() };
}

/**
 * Keeps `publicKey` as `userId`'s public key. Sending the same key again changes nothing.
 *
 * @throws {CoordinatorError} 409 `account_key_exists` if the account has another one.
 */
export async function setPublicKey(
  env: CloudflareBindings,
  userId: string,
  publicKey: Hex,
): Promise<Account> {
  const { outcome } = await env.ACCOUNT_STATE.getByName(userId).setPublicKey(publicKey);
  if (outcome === "taken") {
    throw new CoordinatorError(
      409,
      "account_key_exists",
      "your account was set up with another Master Key; enter its Recovery Phrase instead",
    );
  }
  return { userId, publicKey };
}
