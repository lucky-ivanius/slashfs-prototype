import type { Hex } from "viem";

import type { AccountSummary } from "../durable-objects/account-state.ts";
import { CoordinatorError } from "../lib/errors.ts";

export type Account = { userId: string } & AccountSummary;

export async function getAccount(env: CloudflareBindings, userId: string): Promise<Account> {
  return { userId, ...(await env.ACCOUNT_STATE.getByName(userId).summary()) };
}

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

export async function recordDevice(
  env: CloudflareBindings,
  userId: string,
  deviceId: Hex,
): Promise<Account> {
  return { userId, ...(await env.ACCOUNT_STATE.getByName(userId).recordDevice(deviceId)) };
}

export async function markRecoveryKeyCopied(
  env: CloudflareBindings,
  userId: string,
): Promise<Account> {
  return { userId, ...(await env.ACCOUNT_STATE.getByName(userId).markRecoveryKeyCopied()) };
}
