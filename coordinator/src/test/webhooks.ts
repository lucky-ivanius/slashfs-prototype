/**
 * Clerk's webhooks, as tests send them: signed the way Clerk signs them (Standard Webhooks,
 * through Svix) with the signing secret vite.config.ts puts in the test bindings, or with
 * another one for a forged webhook.
 */

import { env, exports } from "cloudflare:workers";

type SignOptions = {
  /** The message ID Clerk gives each webhook; a retry of one keeps its ID. */
  id?: string;
  /** When it was sent, in seconds since the Unix epoch. Now if not given. */
  timestamp?: number;
  /** Sign with this `whsec_…` secret instead of the one the Coordinator has. */
  secret?: string;
};

let messages = 0;

/** A message ID no other webhook a test sends has. */
export function messageId(): string {
  messages += 1;
  return `msg_test${messages}`;
}

/** A signing secret the Coordinator has never seen. */
export function foreignSecret(): string {
  return `whsec_${btoa(String.fromCharCode(...crypto.getRandomValues(new Uint8Array(32))))}`;
}

/**
 * Sends `event` to the Coordinator's webhook route, signed as Clerk would, and returns the
 * answer.
 */
export async function sendWebhook(event: unknown, options: SignOptions = {}): Promise<Response> {
  const id = options.id ?? messageId();
  const timestamp = options.timestamp ?? Math.floor(Date.now() / 1000);
  const body = JSON.stringify(event);
  const secret = options.secret ?? env.CLERK_WEBHOOK_SIGNING_SECRET;
  const signature = await sign(secret, `${id}.${timestamp}.${body}`);
  return exports.default.fetch("https://coordinator.test/v1/webhooks/clerk", {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "svix-id": id,
      "svix-timestamp": String(timestamp),
      "svix-signature": `v1,${signature}`,
    },
    body,
  });
}

/** Clerk's event for `userId` joining the Organization `organizationId`. */
export function membershipCreated(organizationId: string, userId: string): unknown {
  const event = membershipDeleted(organizationId, userId) as Record<string, unknown>;
  return { ...event, type: "organizationMembership.created" };
}

/** Clerk's event for `userId` leaving the Organization `organizationId`. */
export function membershipDeleted(organizationId: string, userId: string): unknown {
  return {
    type: "organizationMembership.deleted",
    object: "event",
    timestamp: Date.now(),
    data: {
      object: "organization_membership",
      id: `orgmem_${userId}`,
      role: "org:member",
      organization: { object: "organization", id: organizationId, name: "Acme" },
      public_user_data: { user_id: userId, identifier: `${userId}@example.com` },
    },
  };
}

/** HMAC-SHA256 of `content` under the `whsec_…` secret, in base64. */
async function sign(secret: string, content: string): Promise<string> {
  const raw = Uint8Array.from(atob(secret.slice("whsec_".length)), (c) => c.charCodeAt(0));
  const key = await crypto.subtle.importKey("raw", raw, { name: "HMAC", hash: "SHA-256" }, false, [
    "sign",
  ]);
  const mac = new Uint8Array(
    await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(content)),
  );
  return btoa(String.fromCharCode(...mac));
}
