import { DurableObject } from "cloudflare:workers";

const USED_KEY = "usedBytes";

/** One user's uploaded bytes, one instance per Clerk user ID. Nothing is refused for size */
export class UserUsage extends DurableObject<CloudflareBindings> {
  add(bytes: bigint): bigint {
    const after = this.#used() + bytes;
    this.ctx.storage.kv.put(USED_KEY, after);
    return after;
  }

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
