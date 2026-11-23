/** The 0G chain the Worker is configured for (wrangler.jsonc), through viem. */

import {
  type Address,
  type PublicClient,
  createPublicClient,
  defineChain,
  getAddress,
  http,
} from "viem";
import { type PrivateKeyAccount, privateKeyToAccount } from "viem/accounts";

import { CoordinatorError } from "./errors.ts";

export function chainOf(env: CloudflareBindings) {
  return defineChain({
    id: Number(env.ZG_CHAIN_ID),
    name: `0G ${env.ZG_NETWORK}`,
    nativeCurrency: { name: "0G", symbol: "0G", decimals: 18 },
    rpcUrls: { default: { http: [env.ZG_EVM_RPC] } },
  });
}

export function publicClient(env: CloudflareBindings): PublicClient {
  return createPublicClient({ chain: chainOf(env), transport: http(env.ZG_EVM_RPC) });
}

export function flowAddress(env: CloudflareBindings): Address {
  return getAddress(env.ZG_FLOW_CONTRACT);
}

/**
 * The sponsor wallet that pays for every 0G transaction (SPEC §4.2). Its key only ever
 * exists as the SPONSOR_PRIVATE_KEY Cloudflare secret.
 *
 * @throws {CoordinatorError} 500 if the secret is missing or is not a private key. The cause is
 *   not attached, because it could echo part of the key.
 */
export function sponsorAccount(env: CloudflareBindings): PrivateKeyAccount {
  try {
    return privateKeyToAccount(env.SPONSOR_PRIVATE_KEY as `0x${string}`);
  } catch {
    console.error("SPONSOR_PRIVATE_KEY is missing or is not a hex private key");
    throw new CoordinatorError(
      500,
      "misconfigured",
      "the Coordinator's sponsor wallet is not configured",
    );
  }
}
