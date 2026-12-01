import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

export type SetPublicKeyResult = { outcome: "stored" | "same" | "taken" };

export type AccountSummary = {
  publicKey: Hex | null;
  devices: number;
  recoveryKeyCopied: boolean;
};

export const MAX_DEVICES = 100;

const PUBLIC_KEY = "publicKey";
const DEVICES = "devices";
const RECOVERY_KEY_COPIED = "recoveryKeyCopied";

export class AccountState extends DurableObject<CloudflareBindings> {
  /** The first key stored stays, so a Mac set up with another Master Key is refused */
  setPublicKey(publicKey: Hex): SetPublicKeyResult {
    const stored = this.publicKey();
    if (stored === null) {
      this.ctx.storage.kv.put(PUBLIC_KEY, publicKey);
      return { outcome: "stored" };
    }
    return { outcome: stored === publicKey ? "same" : "taken" };
  }

  publicKey(): Hex | null {
    return this.ctx.storage.kv.get<Hex>(PUBLIC_KEY) ?? null;
  }

  summary(): AccountSummary {
    return {
      publicKey: this.publicKey(),
      devices: this.deviceIds().length,
      recoveryKeyCopied: this.ctx.storage.kv.get<boolean>(RECOVERY_KEY_COPIED) ?? false,
    };
  }

  /** Keeps at most `MAX_DEVICES` device IDs. Devices past that are not counted */
  recordDevice(deviceId: Hex): AccountSummary {
    const ids = this.deviceIds();
    if (!ids.includes(deviceId) && ids.length < MAX_DEVICES) {
      this.ctx.storage.kv.put(DEVICES, [...ids, deviceId]);
    }
    return this.summary();
  }

  markRecoveryKeyCopied(): AccountSummary {
    this.ctx.storage.kv.put(RECOVERY_KEY_COPIED, true);
    return this.summary();
  }

  private deviceIds(): Hex[] {
    return this.ctx.storage.kv.get<Hex[]>(DEVICES) ?? [];
  }
}
