/**
 * Test sign-in tokens shaped like Clerk's OAuth access tokens (RFC 9068 JWTs), signed with
 * the per-run key pair that vite.config.ts puts in the test bindings, and a stand-in for
 * the Clerk Backend API endpoint that serves the matching public key.
 */

import { env } from "cloudflare:workers";
import { SignJWT, importPKCS8 } from "jose";

type TokenOptions = {
  clientId?: string;
  /** Seconds from now until the token expires; negative for an expired token. */
  expiresIn?: number;
  /** Sign with a different PKCS#8 key than the one the Coordinator trusts. */
  signingKey?: string;
  /** More claims, such as the Organization Clerk names in some tokens. */
  extraClaims?: Record<string, unknown>;
};

type TestBinding = "TEST_CLERK_SIGNING_KEY" | "TEST_CLERK_JWKS";

export function testBinding(name: TestBinding): string {
  return (env as unknown as Record<TestBinding, string>)[name];
}

/** Where `@clerk/backend` fetches the instance's signing keys. */
const CLERK_JWKS_URL = "https://api.clerk.com/v1/jwks";

/**
 * Wraps a `fetch` so that Clerk's JWKS endpoint answers with the test key, and every other
 * request goes to `next`.
 */
export function withClerkJwks(next: typeof fetch): typeof fetch {
  return async (input, init) => {
    const request = new Request(input, init);
    if (request.url === CLERK_JWKS_URL) {
      return new Response(testBinding("TEST_CLERK_JWKS"), {
        headers: { "content-type": "application/json" },
      });
    }
    return next(request);
  };
}

export async function signInToken(userId: string, options: TokenOptions = {}): Promise<string> {
  const key = await importPKCS8(
    options.signingKey ?? testBinding("TEST_CLERK_SIGNING_KEY"),
    "RS256",
  );
  const now = Math.floor(Date.now() / 1000);
  return new SignJWT({
    ...options.extraClaims,
    client_id: options.clientId ?? env.CLERK_OAUTH_CLIENT_ID,
    scope: "offline_access",
  })
    .setProtectedHeader({ alg: "RS256", typ: "at+jwt", kid: "ins_test" })
    .setIssuer("https://ultimate-lacewing-7485.clerk.accounts.dev")
    .setSubject(userId)
    .setIssuedAt(now)
    .setExpirationTime(now + (options.expiresIn ?? 3600))
    .setJti(crypto.randomUUID())
    .sign(key);
}

/** A fresh PKCS#8 RS256 private key that the Coordinator has never seen. */
export async function foreignSigningKey(): Promise<string> {
  const pair = (await crypto.subtle.generateKey(
    {
      name: "RSASSA-PKCS1-v1_5",
      modulusLength: 2048,
      publicExponent: new Uint8Array([1, 0, 1]),
      hash: "SHA-256",
    },
    true,
    ["sign", "verify"],
  )) as CryptoKeyPair;
  const pkcs8 = new Uint8Array(
    (await crypto.subtle.exportKey("pkcs8", pair.privateKey)) as ArrayBuffer,
  );
  return `-----BEGIN PRIVATE KEY-----\n${btoa(String.fromCharCode(...pkcs8))}\n-----END PRIVATE KEY-----`;
}

export async function bearer(userId: string, options?: TokenOptions): Promise<string> {
  return `Bearer ${await signInToken(userId, options)}`;
}
