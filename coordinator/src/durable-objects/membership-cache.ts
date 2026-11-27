/**
 * What Clerk said about one account's shared Workspaces, kept for up to
 * {@link MEMBERSHIP_CACHE_MS} so that the account's every call doesn't ask Clerk again (SPEC
 * §4.2, ADR-0016). One instance per Clerk user ID.
 *
 * The Coordinator never takes membership from a sign-in token, so this is where every
 * request learns which Organizations the caller belongs to. When the Coordinator changes a
 * membership itself, as when an Admin adds a Member, it forgets the entry at once.
 *
 * Forgetting counts a version up. A request that missed reads the version, asks Clerk, and
 * keeps the answer only if nothing forgot the entry meanwhile, so an answer Clerk gave
 * before a change can't outlive the change.
 */

import { DurableObject } from "cloudflare:workers";

/** How long Clerk's answer is trusted before Clerk is asked again: 5 minutes. */
export const MEMBERSHIP_CACHE_MS = 5 * 60 * 1000;

/** One Clerk Organization an account belongs to: a shared Workspace. */
export type OrganizationMembership = {
  /** The Organization's ID, which is the Workspace's. */
  workspaceId: string;
  /** The Organization's name in Clerk. */
  name: string;
  /** Whether the account is one of its Admins (`org:admin`). */
  admin: boolean;
};

/** What Clerk says about one account. */
export type ClerkMemberships = {
  /** The Organizations it belongs to, in Clerk's order. */
  organizations: OrganizationMembership[];
  /** Whether Clerk lets it create Organizations, which the alpha turns off. */
  canCreateWorkspaces: boolean;
  /** Its email addresses Clerk has verified, in lowercase: where its invitations go. */
  emails: string[];
  /**
   * What to call it in an invitation it sends: its full name in Clerk, or its primary email
   * address when it has none.
   */
  accountName: string | null;
};

/**
 * - `hit`: Clerk's answer, still good.
 * - `miss`: none, or it is too old. `version` is what {@link MembershipCache.remember} takes.
 */
export type Recalled =
  | { outcome: "hit"; memberships: ClerkMemberships }
  | { outcome: "miss"; version: number };

type Stored = { memberships: ClerkMemberships; until: number };

const ENTRY = "entry";
const VERSION = "version";

export class MembershipCache extends DurableObject<CloudflareBindings> {
  /** Clerk's answer, if it is still good at `now`. */
  recall(now: number): Recalled {
    const stored = this.ctx.storage.kv.get<Stored>(ENTRY);
    // An entry kept before Clerk's answer had emails counts as none.
    if (stored === undefined || stored.until <= now || stored.memberships.emails === undefined) {
      return { outcome: "miss", version: this.#version() };
    }
    return { outcome: "hit", memberships: stored.memberships };
  }

  /**
   * Keeps `memberships` until `until`, in milliseconds since the Unix epoch, unless the entry
   * was forgotten since {@link recall} gave `version`.
   */
  remember(memberships: ClerkMemberships, until: number, version: number): void {
    if (version === this.#version()) {
      this.ctx.storage.kv.put<Stored>(ENTRY, { memberships, until });
    }
  }

  /** Forgets Clerk's answer, so the next request asks again. */
  forget(): void {
    this.ctx.storage.kv.delete(ENTRY);
    this.ctx.storage.kv.put(VERSION, this.#version() + 1);
  }

  #version(): number {
    return this.ctx.storage.kv.get<number>(VERSION) ?? 0;
  }
}
