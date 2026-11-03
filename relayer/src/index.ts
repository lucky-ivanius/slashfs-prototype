/**
 * The Relayer Worker (SPEC §4.2). It checks sign-in and quota and pays for 0G transactions.
 * It never sees Drive content or unwrapped keys.
 */

/** Bindings set per Cloudflare environment in wrangler.jsonc. */
export interface Env {
  ZG_NETWORK: "galileo" | "mainnet";
  ZG_CHAIN_ID: string;
  ZG_EVM_RPC: string;
  ZG_INDEXER_RPC: string;
}

export default {
  fetch(request, env) {
    const { pathname } = new URL(request.url);

    if (pathname === "/health") {
      if (request.method !== "GET" && request.method !== "HEAD") {
        return new Response("Method Not Allowed", { status: 405, headers: { allow: "GET, HEAD" } });
      }
      return Response.json({ status: "ok", network: env.ZG_NETWORK });
    }

    return new Response("Not Found", { status: 404 });
  },
} satisfies ExportedHandler<Env>;
