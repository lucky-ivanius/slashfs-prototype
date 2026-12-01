import { DurableObject } from "cloudflare:workers";

export const AGENT_KEY_CACHE_MS = 5 * 60 * 1000;

export type VerifiedAgentKey = {
  workspaceId: string;
  agentId: string;
  apiKeyId: string;
};

type Stored = VerifiedAgentKey & { until: number };

const KEY = "verified";

/**
 * Clerk's answer about one Agent API key, kept for `AGENT_KEY_CACHE_MS`. Named by the SHA-256 of
 * the secret, so the secret is never stored
 */
export class AgentKey extends DurableObject<CloudflareBindings> {
  remember(key: VerifiedAgentKey, until: number): void {
    this.ctx.storage.kv.put<Stored>(KEY, { ...key, until });
  }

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
