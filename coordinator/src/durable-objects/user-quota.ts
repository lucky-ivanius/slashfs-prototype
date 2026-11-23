/**
 * One user's uploaded bytes (SPEC §4.2, §6), counted from the sectors in each Pack's
 * `nodes`. One instance per Clerk user ID, so checking and counting a Commit is atomic
 * without serializing different users.
 *
 * Nothing is refused for size: {@link allowsCommit} allows every Commit, and is where a
 * quota goes if one is added. The class keeps its `UserQuota` name because renaming a
 * Durable Object class would drop the counts already stored.
 */

import { DurableObject } from "cloudflare:workers";

const USED_KEY = "usedBytes";

/** The outcome of a charge: whether it was allowed, and the user's total afterwards. */
export type Charge = { ok: boolean; usedBytes: bigint };

/**
 * Whether a user who has uploaded `usedBytes` may upload `bytes` more. There is no quota
 * (SPEC §6), so it allows every Commit.
 */
export function allowsCommit(_usedBytes: bigint, _bytes: bigint): boolean {
  return true;
}

export class UserQuota extends DurableObject<CloudflareBindings> {
  /** Adds `bytes` to the user's count if {@link allowsCommit} allows them. */
  charge(bytes: bigint): Charge {
    const used = this.#used();
    if (!allowsCommit(used, bytes)) {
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
