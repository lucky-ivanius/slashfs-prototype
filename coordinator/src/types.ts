/** The Hono environment shared by the app, its routes and its middleware. */
export type AppEnv = {
  /** Generated from wrangler.jsonc by `vp run cf-typegen`. */
  Bindings: CloudflareBindings;
  Variables: {
    /** The Clerk user ID of the signed-in caller, set by `requireSignIn`. */
    userId: string;
  };
};
