import { DurableObject } from "cloudflare:workers";

export const MEMBERSHIP_CACHE_MS = 5 * 60 * 1000;

export type OrganizationMembership = {
  workspaceId: string;
  name: string;
  admin: boolean;
};

export type ClerkMemberships = {
  organizations: OrganizationMembership[];
  canCreateWorkspaces: boolean;
  accountName: string | null;
};

export type Recalled =
  | { outcome: "hit"; memberships: ClerkMemberships }
  | { outcome: "miss"; version: number };

type Stored = { memberships: ClerkMemberships; until: number };

const ENTRY = "entry";
const VERSION = "version";

/**
 * Clerk's answer about one account's shared Workspaces, kept for `MEMBERSHIP_CACHE_MS`. One
 * instance per Clerk user ID
 */
export class MembershipCache extends DurableObject<CloudflareBindings> {
  recall(now: number): Recalled {
    const stored = this.ctx.storage.kv.get<Stored>(ENTRY);
    if (
      stored === undefined ||
      stored.until <= now ||
      stored.memberships.accountName === undefined
    ) {
      return { outcome: "miss", version: this.#version() };
    }
    return { outcome: "hit", memberships: stored.memberships };
  }

  /**
   * Keeps `memberships` until `until`, in ms since the Unix epoch, unless `forget` ran since
   * `recall` gave `version`
   */
  remember(memberships: ClerkMemberships, until: number, version: number): void {
    if (version === this.#version()) {
      this.ctx.storage.kv.put<Stored>(ENTRY, { memberships, until });
    }
  }

  forget(): void {
    this.ctx.storage.kv.delete(ENTRY);
    this.ctx.storage.kv.put(VERSION, this.#version() + 1);
  }

  #version(): number {
    return this.ctx.storage.kv.get<number>(VERSION) ?? 0;
  }
}
