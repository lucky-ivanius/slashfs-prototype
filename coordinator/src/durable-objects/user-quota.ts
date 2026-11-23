/**
 * One user's upload quota (SPEC §4.2, §6): 100 GiB of Pack bytes, counted from the sectors
 * in each Pack's `nodes`. One instance per Clerk user ID, so checking and charging a
 * Commit is atomic without serializing different users.
 */

import { DurableObject } from "cloudflare:workers";

/** Bytes each user may upload (SPEC §6). */
export const QUOTA_BYTES = 100n * 1024n ** 3n;

const USED_KEY = "usedBytes";

/** The outcome of a charge: whether it fit, and the user's total afterwards. */
export type Charge = { ok: boolean; usedBytes: bigint };

export class UserQuota extends DurableObject<CloudflareBindings> {
  /**
   * Charges `bytes` if they fit in what is left of the quota. A charge that doesn't fit
   * changes nothing.
   */
  charge(bytes: bigint): Charge {
    const used = this.#used();
    if (used + bytes > QUOTA_BYTES) {
      return { ok: false, usedBytes: used };
    }
    this.ctx.storage.kv.put(USED_KEY, used + bytes);
    return { ok: true, usedBytes: used + bytes };
  }

  /** Gives back a charge whose transaction never reached the chain or reverted. */
  refund(bytes: bigint): bigint {
    const used = this.#used();
    const after = used > bytes ? used - bytes : 0n;
    this.ctx.storage.kv.put(USED_KEY, after);
    return after;
  }

  #used(): bigint {
    return this.ctx.storage.kv.get<bigint>(USED_KEY) ?? 0n;
  }
}
