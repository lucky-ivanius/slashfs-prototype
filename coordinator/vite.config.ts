import { generateKeyPairSync } from "node:crypto";

import { cloudflare } from "@cloudflare/vite-plugin";
import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vite-plus";

// Written by `vp run cf-typegen` (wrangler types); never edited by hand.
const generated = ["worker-configuration.d.ts"];

/**
 * Test-only bindings. They stand in a key pair made for this run for the Clerk instance's
 * signing key, so tests can sign their own sign-in tokens and serve the matching JWKS in
 * place of Clerk's Backend API, give Clerk's webhooks a signing secret tests sign with, and
 * give the sponsor wallet a well-known development key (Anvil's first account). None of
 * them ever holds real funds or users.
 */
function testBindings(): Record<string, string> {
  const clerk = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const sponsorKey = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
  const clerkSecretKey = "sk_test_slashfs-coordinator-test";
  // A Standard Webhooks secret: `whsec_` and 32 bytes in base64.
  const webhookSecret = `whsec_${Buffer.alloc(32, 7).toString("base64")}`;
  // Wrangler checks required secrets against process.env; this keeps it from warning.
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
  // Tests run inside workerd with the top-level (Galileo) bindings from wrangler.jsonc,
  // plus the test-only bindings above. The dev plugin starts its own server, which clashes
  // with Vitest's, so only one loads.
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
    // Each test file's first request loads the whole Worker bundle. On CI, with the files
    // running in parallel, that alone took 3 to 5 s, past Vitest's 5 s default.
    testTimeout: 20_000,
  },
});
