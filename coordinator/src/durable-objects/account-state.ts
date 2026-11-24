/**
 * One account's keys (SPEC §4.2, ADR-0016): its X25519 public key, derived from its Master
 * Key on the user's Mac and sent at the first sign-in. One instance per Clerk user ID.
 *
 * The first key stored stays. A Mac that set the account up with another Master Key is
 * refused, so two Macs setting up one account at once can't end up with two Master Keys.
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

/**
 * - `stored`: the account had no public key, and now has this one.
 * - `same`: it already had this one, so nothing changed.
 * - `taken`: it already has another one, which it keeps.
 */
export type SetPublicKeyResult = { outcome: "stored" | "same" | "taken" };

const PUBLIC_KEY = "publicKey";

export class AccountState extends DurableObject<CloudflareBindings> {
  /** Keeps `publicKey` as the account's public key, unless it has another one. */
  setPublicKey(publicKey: Hex): SetPublicKeyResult {
    const stored = this.publicKey();
    if (stored === null) {
      this.ctx.storage.kv.put(PUBLIC_KEY, publicKey);
      return { outcome: "stored" };
    }
    return { outcome: stored === publicKey ? "same" : "taken" };
  }

  /** The account's public key, or null before its first sign-in with a Master Key. */
  publicKey(): Hex | null {
    return this.ctx.storage.kv.get<Hex>(PUBLIC_KEY) ?? null;
  }
}
