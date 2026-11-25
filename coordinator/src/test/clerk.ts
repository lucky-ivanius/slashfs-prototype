/**
 * A stand-in for the API-key endpoints of Clerk's Backend API, which the Coordinator makes,
 * verifies and revokes Agents' keys through (ADR-0018). It answers in Clerk's shapes, so the
 * Coordinator's real `@clerk/backend` client talks to it.
 */

/** One API key, as the fake keeps it. */
export type FakeKey = {
  id: string;
  secret: string;
  name: string;
  subject: string;
  claims: Record<string, unknown> | null;
  createdBy: string | null;
  revoked: boolean;
};

/** Clerk serves API keys without the API version in the path. */
const BASE = "https://api.clerk.com/api_keys";

export class FakeClerk {
  readonly keys: FakeKey[] = [];
  /** How many times the Coordinator asked to verify a key. */
  verifications = 0;
  /** When set, every call fails with this HTTP status. */
  failWith: number | null = null;

  /** Forgets every key and count, and stops failing. */
  reset(): void {
    this.keys.length = 0;
    this.verifications = 0;
    this.failWith = null;
  }

  /**
   * Makes a key outside the Coordinator, as a user can through Clerk's Frontend API, and
   * returns its secret.
   */
  userMadeKey(subject: string, claims: Record<string, unknown> | null = null): string {
    return this.#add({ name: "my own key", subject, claims, createdBy: subject }).secret;
  }

  /** Wraps a `fetch` so that Clerk's API-key endpoints answer from this fake. */
  wrap(next: typeof fetch): typeof fetch {
    return async (input, init) => {
      const request = new Request(input, init);
      if (request.url === BASE || request.url.startsWith(`${BASE}/`)) {
        return this.#answer(request);
      }
      return next(request);
    };
  }

  async #answer(request: Request): Promise<Response> {
    if (this.failWith !== null) {
      return clerkError(this.failWith, "unexpected_error", "Clerk is failing on purpose");
    }
    const path = request.url.slice(BASE.length);
    const body = (await request.json().catch(() => ({}))) as Record<string, unknown>;
    if (request.method === "POST" && path === "") {
      const key = this.#add({
        name: String(body.name),
        subject: String(body.subject),
        claims: (body.claims as Record<string, unknown> | null) ?? null,
        createdBy: (body.created_by as string | null) ?? null,
      });
      return json(200, apiKeyJson(key, true));
    }
    if (request.method === "POST" && path === "/verify") {
      this.verifications += 1;
      const key = this.keys.find((k) => k.secret === body.secret);
      if (key === undefined || key.revoked) {
        return clerkError(404, "api_key_not_found", "the API key is not valid");
      }
      return json(200, apiKeyJson(key, false));
    }
    const revoke = /^\/([^/]+)\/revoke$/.exec(path);
    if (request.method === "POST" && revoke !== null) {
      const key = this.keys.find((k) => k.id === revoke[1]);
      if (key === undefined) {
        return clerkError(404, "resource_not_found", "no such API key");
      }
      key.revoked = true;
      return json(200, apiKeyJson(key, false));
    }
    return clerkError(404, "resource_not_found", `the fake has no ${request.method} ${path}`);
  }

  #add(fields: Omit<FakeKey, "id" | "secret" | "revoked">): FakeKey {
    const n = this.keys.length + 1;
    const key = {
      ...fields,
      id: `ak_id_${n}_${crypto.randomUUID()}`,
      secret: `ak_secret_${n}_${crypto.randomUUID()}`,
      revoked: false,
    };
    this.keys.push(key);
    return key;
  }
}

function apiKeyJson(key: FakeKey, withSecret: boolean): Record<string, unknown> {
  const now = Date.now();
  return {
    object: "api_key",
    id: key.id,
    type: "api_key",
    name: key.name,
    subject: key.subject,
    scopes: [],
    claims: key.claims,
    revoked: key.revoked,
    revocation_reason: null,
    expired: false,
    expiration: null,
    created_by: key.createdBy,
    description: null,
    last_used_at: null,
    created_at: now,
    updated_at: now,
    ...(withSecret ? { secret: key.secret } : {}),
  };
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function clerkError(status: number, code: string, message: string): Response {
  return json(status, { errors: [{ code, message, long_message: message }] });
}
