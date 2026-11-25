/**
 * The sign-in check (SPEC §4.2). `slashfs login` gets an OAuth access token from the Clerk
 * instance's OAuth application; the client sends it as a bearer token on every call.
 *
 * `@clerk/hono` verifies the token: its signature against the instance's keys (fetched with
 * CLERK_SECRET_KEY and cached), its type and its expiry. It accepts both of Clerk's access
 * token formats, JWT and opaque. This middleware then checks the token was issued to our
 * OAuth application, because every OAuth application on the instance gets tokens signed
 * with the same keys.
 *
 * Invites are enforced by Clerk: the instance only lets invited people sign up, so any
 * valid token from our OAuth application belongs to an invited account.
 *
 * An Agent sends the Clerk API key from its Agent token instead, which starts with `ak_`
 * (ADR-0018). Only the routes behind {@link requireCaller}, the Drives and Commits, take
 * one; `services/agents.ts` checks it.
 */

import { clerkMiddleware, getAuth } from "@clerk/hono";
import type { Context } from "hono";
import { createMiddleware } from "hono/factory";

import { CoordinatorError, notSignedIn } from "../lib/errors.ts";
import { agentCaller } from "../services/agents.ts";
import type { AppEnv } from "../types.ts";

/** Reads CLERK_SECRET_KEY and CLERK_PUBLISHABLE_KEY from the bindings on each request. */
const clerk = clerkMiddleware();

/** What a Clerk API key starts with. */
const API_KEY_PREFIX = "ak_";

/**
 * Lets the request through only with a person's valid sign-in token, and sets `userId` and
 * `caller` to the Clerk user it was issued to.
 *
 * @throws {CoordinatorError} 401 if the token is missing, invalid, expired or issued to another
 *   application; 403 `not_for_agents` for an Agent's token; 500 if the Clerk keys are not
 *   configured.
 */
export const requireSignIn = createMiddleware<AppEnv>(async (c, next) => {
  const token = bearerToken(c);
  if (token.startsWith(API_KEY_PREFIX)) {
    throw new CoordinatorError(403, "not_for_agents", "an Agent can't make this call");
  }
  return member(c, next);
});

/**
 * Lets the request through with a person's valid sign-in token, or an Agent's API key, and
 * sets `caller` to who it is.
 *
 * @throws {CoordinatorError} 401 if the token is missing or not valid, or its Agent was
 *   removed; 502 if Clerk can't be asked about an Agent's key.
 */
export const requireCaller = createMiddleware<AppEnv>(async (c, next) => {
  const token = bearerToken(c);
  if (token.startsWith(API_KEY_PREFIX)) {
    c.set("caller", await agentCaller(c.env, token));
    return next();
  }
  return member(c, next);
});

/**
 * The bearer token, once the Coordinator is set up to check it.
 *
 * @throws {CoordinatorError} 401 if there is none; 500 if the Clerk keys are not configured.
 */
function bearerToken(c: Context<AppEnv>): string {
  if (!c.env.CLERK_SECRET_KEY || !c.env.CLERK_PUBLISHABLE_KEY.startsWith("pk_")) {
    console.error("CLERK_SECRET_KEY or CLERK_PUBLISHABLE_KEY is not set");
    throw new CoordinatorError(500, "misconfigured", "the Coordinator's sign-in is not configured");
  }
  const match = /^Bearer (\S+)$/i.exec(c.req.header("authorization") ?? "");
  if (match?.[1] === undefined) {
    throw notSignedIn("this call needs a sign-in token");
  }
  return match[1];
}

/** Checks a person's OAuth access token with Clerk, then runs `next`. */
async function member(c: Context<AppEnv>, next: () => Promise<void>) {
  return clerk(c, async () => {
    const auth = getAuth(c, { acceptsToken: "oauth_token" });
    if (!auth.isAuthenticated) {
      throw notSignedIn("the sign-in token is not valid or has expired");
    }
    if (auth.clientId !== c.env.CLERK_OAUTH_CLIENT_ID) {
      throw notSignedIn("the sign-in token was issued to a different application");
    }
    if (!auth.userId.startsWith("user_")) {
      throw notSignedIn("the sign-in token does not name a user");
    }
    c.set("userId", auth.userId);
    c.set("caller", { kind: "member", userId: auth.userId });
    await next();
  });
}
