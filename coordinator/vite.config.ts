import { generateKeyPairSync } from "node:crypto";

import { cloudflare } from "@cloudflare/vite-plugin";
import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vite-plus";

const generated = ["worker-configuration.d.ts"];

function testBindings(): Record<string, string> {
  const clerk = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const sponsorKey = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
  const clerkSecretKey = "sk_test_slashfs-coordinator-test";
  const webhookSecret = `whsec_${Buffer.alloc(32, 7).toString("base64")}`;
  process.env.SPONSOR_PRIVATE_KEY ??= sponsorKey;
  process.env.CLERK_SECRET_KEY ??= clerkSecretKey;
  process.env.CLERK_WEBHOOK_SIGNING_SECRET ??= webhookSecret;
  const jwk = { ...clerk.publicKey.export({ format: "jwk" }), kid: "ins_test", alg: "RS256" };
  return {
    CLERK_SECRET_KEY: clerkSecretKey,
    CLERK_WEBHOOK_SIGNING_SECRET: webhookSecret,
    CLERK_OAUTH_CLIENT_ID: "slashfs-cli-test",
    TEST_CLERK_SIGNING_KEY: clerk.privateKey.export({ type: "pkcs8", format: "pem" }).toString(),
    TEST_CLERK_JWKS: JSON.stringify({ keys: [{ ...jwk, use: "sig" }] }),
    SPONSOR_PRIVATE_KEY: sponsorKey,
  };
}

export default defineConfig({
  plugins: process.env.VITEST
    ? [
        cloudflareTest({
          wrangler: { configPath: "./wrangler.jsonc" },
          miniflare: { bindings: testBindings() },
        }),
      ]
    : [cloudflare({ viteEnvironment: { name: "worker" } })],
  fmt: {
    ignorePatterns: generated,
  },
  lint: {
    ignorePatterns: generated,
    jsPlugins: [{ name: "vite-plus", specifier: "vite-plus/oxlint-plugin" }],
    rules: { "vite-plus/prefer-vite-plus-imports": "error" },
    options: { typeAware: true, typeCheck: true },
  },
  test: {
    include: ["src/**/*.test.ts"],
    testTimeout: 20_000,
  },
});
