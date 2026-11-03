import { cloudflare } from "@cloudflare/vite-plugin";
import { defineConfig } from "vite-plus";

// Written by `vp run cf-typegen` (wrangler types); never edited by hand.
const generated = ["worker-configuration.d.ts"];

export default defineConfig({
  // The Cloudflare plugin starts its own dev server, which clashes with the one Vitest
  // creates, so tests run the Worker's handler directly in Node instead.
  plugins: process.env.VITEST ? [] : [cloudflare({ viteEnvironment: { name: "worker" } })],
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
