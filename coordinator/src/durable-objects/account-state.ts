/**
 * One account's keys and devices (SPEC §4.2, §5.8, ADR-0016, ADR-0019). One instance per Clerk
 * user ID. It keeps:
 *
 * - the account's X25519 public key, derived from its Master Key on the user's Mac and sent at
 *   the first sign-in. The first key stored stays. A Mac that set the account up with another
 *   Master Key is refused, so two Macs setting up one account at once can't end up with two
 *   Master Keys;
 * - the random device IDs of the Macs that have opened the account's Drives, up to
 *   {@link MAX_DEVICES};
 * - whether the user has copied their Recovery Key.
 *
 * The app reminds the user to copy their Recovery Key while the account has at most one device
 * and the key isn't copied.
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

/**
 * - `stored`: the account had no public key, and now has this one.
 * - `same`: it already had this one, so nothing changed.
 * - `taken`: it already has another one, which it keeps.
 */
export type SetPublicKeyResult = { outcome: "stored" | "same" | "taken" };

/** What the account keeps, as the signed-in user reads it. */
export type AccountSummary = {
  publicKey: Hex | null;
  /** How many devices have opened the account's Drives. */
  devices: number;
  recoveryKeyCopied: boolean;
};

/**
 * The most device IDs an account keeps. The reminder only asks whether there are two, so a
 * device past this many is not kept, and the count stays at this many.
 */
export const MAX_DEVICES = 100;

const PUBLIC_KEY = "publicKey";
const DEVICES = "devices";
const RECOVERY_KEY_COPIED = "recoveryKeyCopied";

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

  /** Everything the account keeps. */
  summary(): AccountSummary {
    return {
      publicKey: this.publicKey(),
      devices: this.deviceIds().length,
      recoveryKeyCopied: this.ctx.storage.kv.get<boolean>(RECOVERY_KEY_COPIED) ?? false,
    };
  }

  /** Records that the device `deviceId` opened one of the account's Drives. */
  recordDevice(deviceId: Hex): AccountSummary {
    const ids = this.deviceIds();
    if (!ids.includes(deviceId) && ids.length < MAX_DEVICES) {
      this.ctx.storage.kv.put(DEVICES, [...ids, deviceId]);
    }
    return this.summary();
  }

  /** Records that the user copied their Recovery Key. */
  markRecoveryKeyCopied(): AccountSummary {
    this.ctx.storage.kv.put(RECOVERY_KEY_COPIED, true);
    return this.summary();
  }

  private deviceIds(): Hex[] {
    return this.ctx.storage.kv.get<Hex[]>(DEVICES) ?? [];
  }
}
