import { describe, expect, it } from "vite-plus/test";

import app from "./index.ts";

const env: CloudflareBindings = {
  ZG_NETWORK: "galileo",
  ZG_CHAIN_ID: "16602",
  ZG_EVM_RPC: "https://evmrpc-testnet.0g.ai",
  ZG_INDEXER_RPC: "https://indexer-storage-testnet-turbo.0g.ai",
};

function fetchWorker(path: string, init?: RequestInit): Promise<Response> {
  return Promise.resolve(app.request(path, init, env));
}

describe("GET /health", () => {
  it("answers ok with the 0G network the Worker is configured for", async () => {
    const response = await fetchWorker("/health");

    expect(response.status).toBe(200);
    expect(await response.json()).toEqual({ status: "ok", network: "galileo" });
  });

  it("rejects other methods", async () => {
    const response = await fetchWorker("/health", { method: "POST" });

    expect(response.status).toBe(405);
    expect(response.headers.get("allow")).toBe("GET, HEAD");
  });
});

it("answers 404 for unknown paths", async () => {
  const response = await fetchWorker("/nope");

  expect(response.status).toBe(404);
});
