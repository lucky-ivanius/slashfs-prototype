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
 */

import { clerkMiddleware, getAuth } from "@clerk/hono";
import { createMiddleware } from "hono/factory";

import { CoordinatorError } from "../lib/errors.ts";
import type { AppEnv } from "../types.ts";

/** Reads CLERK_SECRET_KEY and CLERK_PUBLISHABLE_KEY from the bindings on each request. */
const clerk = clerkMiddleware();

/**
 * Lets the request through only with a valid sign-in token, and sets `userId` to the Clerk
 * user it was issued to.
 *
 * @throws {CoordinatorError} 401 if the token is missing, invalid, expired or issued to another
 *   application; 500 if the Clerk keys are not configured.
 */
export const requireSignIn = createMiddleware<AppEnv>(async (c, next) => {
  if (!c.env.CLERK_SECRET_KEY || !c.env.CLERK_PUBLISHABLE_KEY.startsWith("pk_")) {
    console.error("CLERK_SECRET_KEY or CLERK_PUBLISHABLE_KEY is not set");
    throw new CoordinatorError(500, "misconfigured", "the Coordinator's sign-in is not configured");
  }
  if (!/^Bearer \S+$/i.test(c.req.header("authorization") ?? "")) {
    throw notSignedIn("this call needs a sign-in token");
  }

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
    await next();
  });
});

function notSignedIn(reason: string): CoordinatorError {
  return new CoordinatorError(401, "not_signed_in", `${reason}; run \`slashfs login\``);
}
