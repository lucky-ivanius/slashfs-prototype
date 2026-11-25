/**
 * An account's public key, its devices and whether its Recovery Key was copied (SPEC §4.2,
 * §5.8, ADR-0016, ADR-0019), kept in its {@link AccountState}.
 */

import type { Hex } from "viem";

import type { AccountSummary } from "../durable-objects/account-state.ts";
import { CoordinatorError } from "../lib/errors.ts";

/** An account as the signed-in user sees it. */
export type Account = { userId: string } & AccountSummary;

export async function getAccount(env: CloudflareBindings, userId: string): Promise<Account> {
  return { userId, ...(await env.ACCOUNT_STATE.getByName(userId).summary()) };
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
      "your account was set up with another Master Key; nothing was changed",
    );
  }
  return getAccount(env, userId);
}

/** Records that the device `deviceId` opened one of `userId`'s Drives. */
export async function recordDevice(
  env: CloudflareBindings,
  userId: string,
  deviceId: Hex,
): Promise<Account> {
  return { userId, ...(await env.ACCOUNT_STATE.getByName(userId).recordDevice(deviceId)) };
}

/** Records that `userId` copied their Recovery Key. */
export async function markRecoveryKeyCopied(
  env: CloudflareBindings,
  userId: string,
): Promise<Account> {
  return { userId, ...(await env.ACCOUNT_STATE.getByName(userId).markRecoveryKeyCopied()) };
}
