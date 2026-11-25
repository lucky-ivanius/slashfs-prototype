/**
 * What Clerk said about one Agent's API key, kept for up to {@link AGENT_KEY_CACHE_MS} so
 * that an Agent's every call doesn't ask Clerk again (SPEC §4.2, ADR-0018). One instance per
 * API key, named by the SHA-256 of its secret, so the secret itself is never stored.
 *
 * Removing an Agent forgets its entry at once. The Coordinator also checks on every call that
 * the Agent is still in its Workspace, with this key, so a removed Agent is refused even
 * before its entry is gone.
 */

import { DurableObject } from "cloudflare:workers";

/** How long a verified key is trusted before Clerk is asked again: 5 minutes. */
export const AGENT_KEY_CACHE_MS = 5 * 60 * 1000;

/** An API key Clerk verified as an Agent's. */
export type VerifiedAgentKey = {
  workspaceId: string;
  agentId: string;
  /** Clerk's ID for the key, which the Agent's record must name. */
  apiKeyId: string;
};

type Stored = VerifiedAgentKey & { until: number };

const KEY = "verified";

export class AgentKey extends DurableObject<CloudflareBindings> {
  /** Keeps `key` as verified until `until`, in milliseconds since the Unix epoch. */
  remember(key: VerifiedAgentKey, until: number): void {
    this.ctx.storage.kv.put<Stored>(KEY, { ...key, until });
  }

  /** The key, if it was verified and that is still good at `now`. */
  recall(now: number): VerifiedAgentKey | null {
    const stored = this.ctx.storage.kv.get<Stored>(KEY);
    if (stored === undefined || stored.until <= now) {
      return null;
    }
    const { workspaceId, agentId, apiKeyId } = stored;
    return { workspaceId, agentId, apiKeyId };
  }

  forget(): void {
    this.ctx.storage.kv.delete(KEY);
  }
}
