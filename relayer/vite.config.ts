import { cloudflare } from "@cloudflare/vite-plugin";
import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vite-plus";

// Written by `vp run cf-typegen` (wrangler types); never edited by hand.
const generated = ["worker-configuration.d.ts"];

export default defineConfig({
  // Tests run inside workerd with the top-level (Galileo) bindings from wrangler.jsonc.
  // The dev plugin starts its own server, which clashes with Vitest's, so only one loads.
  plugins: process.env.VITEST
    ? [cloudflareTest({ wrangler: { configPath: "./wrangler.jsonc" } })]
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
  },
});
