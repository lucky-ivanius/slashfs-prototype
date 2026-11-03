import { cloudflare } from "@cloudflare/vite-plugin";
import { defineConfig } from "vite-plus";

export default defineConfig({
  // The Cloudflare plugin starts its own dev server, which clashes with the one Vitest
  // creates, so tests run the Worker's handler directly in Node instead.
  plugins: process.env.VITEST ? [] : [cloudflare({ viteEnvironment: { name: "worker" } })],
  fmt: {},
  lint: {
    jsPlugins: [{ name: "vite-plus", specifier: "vite-plus/oxlint-plugin" }],
    rules: { "vite-plus/prefer-vite-plus-imports": "error" },
    options: { typeAware: true, typeCheck: true },
  },
  test: {
    include: ["src/**/*.test.ts"],
  },
});
