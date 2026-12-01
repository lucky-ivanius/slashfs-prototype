import { clerkMiddleware, getAuth } from "@clerk/hono";
import type { Context } from "hono";
import { createMiddleware } from "hono/factory";

import { CoordinatorError, notSignedIn } from "../lib/errors.ts";
import { agentCaller } from "../services/agents.ts";
import type { AppEnv } from "../types.ts";

const clerk = clerkMiddleware();

const API_KEY_PREFIX = "ak_";

/** Accepts only a person's sign-in token. An Agent's API key gets 403 `not_for_agents` */
export const requireSignIn = createMiddleware<AppEnv>(async (c, next) => {
  const token = bearerToken(c);
  if (token.startsWith(API_KEY_PREFIX)) {
    throw new CoordinatorError(403, "not_for_agents", "an Agent can't make this call");
  }
  return member(c, next);
});

export const requireCaller = createMiddleware<AppEnv>(async (c, next) => {
  const token = bearerToken(c);
  if (token.startsWith(API_KEY_PREFIX)) {
    c.set("caller", await agentCaller(c.env, token));
    return next();
  }
  return member(c, next);
});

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

/**
 * Checks the token was issued to our OAuth application, since every application on the Clerk
 * instance gets tokens signed with the same keys
 */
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
