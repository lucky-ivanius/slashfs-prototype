import { exports } from "cloudflare:workers";
import { describe, expect, it } from "vite-plus/test";

function fetchWorker(path: string, init?: RequestInit): Promise<Response> {
  return exports.default.fetch(`https://coordinator.test${path}`, init);
}

describe("GET /health", () => {
  it("answers ok with the 0G network the Worker is configured for", async () => {
    const response = await fetchWorker("/health");

    expect(response.status).toBe(200);
    expect(await response.json()).toEqual({ status: "ok", network: "testnet" });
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
