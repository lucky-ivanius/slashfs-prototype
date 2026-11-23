/**
 * One user's uploaded bytes (SPEC §4.2, §6), counted from the sectors in each Pack's
 * `nodes`. One instance per Clerk user ID, so counting a Commit is atomic without
 * serializing different users. Nothing is refused for size.
 */

import { DurableObject } from "cloudflare:workers";

const USED_KEY = "usedBytes";

export class UserUsage extends DurableObject<CloudflareBindings> {
  /** Adds `bytes` to the user's count and returns the total afterwards. */
  add(bytes: bigint): bigint {
    const after = this.#used() + bytes;
    this.ctx.storage.kv.put(USED_KEY, after);
    return after;
  }

  /** Takes back bytes whose transaction never reached the chain or reverted. */
  remove(bytes: bigint): bigint {
    const used = this.#used();
    const after = used > bytes ? used - bytes : 0n;
    this.ctx.storage.kv.put(USED_KEY, after);
    return after;
  }

  #used(): bigint {
    return this.ctx.storage.kv.get<bigint>(USED_KEY) ?? 0n;
  }
}
