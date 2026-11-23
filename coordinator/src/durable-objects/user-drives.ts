/**
 * The IDs of the Drives one user owns, so a new Mac can find them (SPEC §5.6). One instance
 * per Clerk user ID.
 *
 * Ownership itself lives in each Drive's {@link DriveState}, which is the one to ask. This
 * list only says where to look: an ID can outlive a Drive creation that failed half-way, so
 * readers check each Drive's state and skip the ones the user doesn't own.
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

/** The most Drives one user may have, which bounds the work of listing them. */
export const MAX_DRIVES_PER_USER = 100;

const PREFIX = "drive:";

export class UserDrives extends DurableObject<CloudflareBindings> {
  /**
   * Adds `driveId` to the list. Returns false, and changes nothing, if the user already has
   * {@link MAX_DRIVES_PER_USER} other Drives.
   */
  add(driveId: Hex): boolean {
    const key = PREFIX + driveId;
    if (this.ctx.storage.kv.get(key) !== undefined) {
      return true;
    }
    if (this.list().length >= MAX_DRIVES_PER_USER) {
      return false;
    }
    this.ctx.storage.kv.put(key, true);
    return true;
  }

  remove(driveId: Hex): void {
    this.ctx.storage.kv.delete(PREFIX + driveId);
  }

  list(): Hex[] {
    return Array.from(this.ctx.storage.kv.list({ prefix: PREFIX }), ([key]) =>
      key.slice(PREFIX.length),
    ) as Hex[];
  }
}
