import type { Hex } from "viem";

import type { AgentDrive } from "./durable-objects/workspace-state.ts";

/**
 * Who is calling: a person signed in with Clerk, or an Agent signed in with its API key
 * (ADR-0018).
 */
export type Caller =
  | { kind: "member"; userId: string }
  | { kind: "agent"; workspaceId: string; agentId: Hex; drives: AgentDrive[] };

/** The Hono environment shared by the app, its routes and its middleware. */
export type AppEnv = {
  /** Generated from wrangler.jsonc by `vp run cf-typegen`. */
  Bindings: CloudflareBindings;
  Variables: {
    /**
     * The Clerk user ID of the signed-in person, set by `requireSignIn`. Routes that also
     * take Agents read {@link caller} instead.
     */
    userId: string;
    /** Who is calling, set by `requireSignIn` and `requireCaller`. */
    caller: Caller;
  };
};
