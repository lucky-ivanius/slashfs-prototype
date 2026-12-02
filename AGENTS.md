## Agent skills

### Issue tracker

Issues and PRDs are tracked in GitHub Issues for `0verlabs/slashfs`, using the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Five triage roles map to the labels `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, and `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

## Repo layout

- `crates/` is the Rust client, one Cargo workspace (`core`, `nfs`, `fuse`, `client`, `cli`, `ffi`, `zg`). It uses `cargo`, not `vp`.
  - `crates/client` (`slashfs-client`) is what every Client does beyond the engine, shared by the CLI and the macOS app (ADR-0013): sign-in, deciding whether a command runs as an Agent or as the account, Drives, seeding a Drive from a folder, the network services, and mounting, with waiting for Pending and the lost-Pending record. Several mounts may write to one Drive at once; `slashfs-core` merges a Commit that loses the Head's compare-and-swap (ADR-0014). Its API carries no `clap`, no terminal output, no wording for a UI and no macOS types; it reports mounts as structured status and events. Platform pieces sit behind traits: `SecretStore`, `RecordStore`, `MountAdapter`, `MemoryPressureSignal` and `LoginItem`. Its `macos` module has the macOS adapter (loopback NFS), the memory-pressure signal and `LegacyKeychain`, the CLI's `SecretStore` in the legacy Keychain, and `testing` has fakes of the Coordinator, the stores, the mount adapter and memory pressure. Nothing in Rust starts the app at login, so the macOS app has its own `LoginItem` protocol in SlashfsKit, implemented with `SMAppService`. Front-end code goes in the front end, and anything both front ends need goes here.
  - `crates/fuse` (`slashfs-fuse`) is the Linux mount adapter: a FUSE 3 file system over `fuser`, which links no libfuse. The crate is empty on other OSes, and `crates/nfs` builds its mount module on macOS only. `slashfs-client`'s `linux` module wraps it as the Linux `MountAdapter`, with the cgroup-aware RAM size and memory pressure.
  - `crates/cli` is one CLI with one command tree on macOS and Linux, a front end over `slashfs-client` (ADR-0025). `SLASHFS_NETWORK` (`mainnet` or `testnet`) picks the Network; there is no `--network` flag. On Linux, account commands fail until the Secret Service store lands, so Agents sign in with `SLASHFS_AGENT_TOKEN`. The `mainnet` feature makes the Network default to 0G mainnet; `.github/workflows/release.yml` builds the static musl binaries with it for each `v<version>` tag.
  - `crates/zg` (`slashfs-zg`) is the client's own minimal 0G client (ADR-0007). It knows only 0G concepts, and must not depend on the 0G SDK, `ethers` or another EVM library.
  - `crates/ffi` (`slashfs-ffi`) exposes `slashfs-client` to Swift through UniFFI, as a static library the app links. Its API has async calls and a `ClientError` whose cases a UI can tell apart, and no macOS types or English for the menu. It also holds the app's `SecretStore`, the data protection keychain. It has no tests of its own. The `uniffi-bindgen` binary needs `--features bindgen`.
- `apps/macos/` is the macOS menu bar app (ADR-0013), outside the Cargo workspace. See `apps/macos/README.md`.
  - `SlashfsKit/` is a local Swift package: `SlashfsFFI` (the generated bindings and the XCFramework, not committed) and `SlashfsKit` (the `SlashfsClient` protocol the generated `Client` conforms to, and `MenuModel`, which turns state into the menu's words). Logic goes here, tested with Swift Testing against `FakeClient`.
  - `slashfs/` is the app target: SwiftUI views and the AppKit and Security calls only.
  - `project.yml` is the XcodeGen spec. Never commit `slashfs.xcodeproj`.
  - Menu wording says "uploaded" and "another Mac", never "saved", "Commit" or "Pending".
- `tools/` holds standalone helpers outside the Cargo workspace. `tools/zg-golden` runs the pinned 0G SDK to write `slashfs-zg`'s golden-vector fixtures; see its README.
- `scripts/` holds scripts you run by hand. `scripts/testnet-smoke.sh` is the testnet smoke test, run with your own `slashfs login` session. `scripts/cli-help.sh <path/to/slashfs>` runs `--help` for every command, as CI does on both OSes.
- `coordinator/` is the Coordinator, a Cloudflare Worker. It is the only Vite+ project. Run every `vp` command from `coordinator/`. The repo root has no `package.json`.
- `spikes/` holds throwaway Phase 0 experiments, outside the Cargo workspace. Don't build on them.

## Rust client checks

Run from the repo root before you hand off a change:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Code behind `cfg(target_os = "linux")` builds only on Linux, and `cargo fmt` on macOS skips it. For a change to the Linux side, run the same checks on Linux too, plus the real FUSE mounts, as CI's `client-linux` job does:

```sh
cargo test -p slashfs-fuse --test real_mount --locked -- --ignored --test-threads=1
cargo test -p slashfs-client --test fuse_mount --locked -- --ignored --test-threads=1
```

## macOS app checks

Run from `apps/macos/` before you hand off a change to the app or to `slashfs-ffi`:

```sh
scripts/build-rust.sh
xcodegen generate
xcodebuild -scheme slashfs -destination 'platform=macOS,arch=arm64' -derivedDataPath build CODE_SIGNING_ALLOWED=NO test
```

`scripts/build-rust.sh` rebuilds the XCFramework and the Swift bindings; run it after every Rust change. Debug builds are signed ad hoc and keep their session in the login keychain, so running the app needs no Apple Developer team. `Config/Local.xcconfig` (see `Local.xcconfig.example`) signs it with a team, for the data protection keychain that Release builds require.

## Coordinator conventions

- Routing uses Hono. Type the app as `new Hono<{ Bindings: CloudflareBindings }>()`.
- `CloudflareBindings` and the Workers runtime types come from `worker-configuration.d.ts`, which `vp run cf-typegen` generates from `wrangler.jsonc`. Rerun it after every change to `wrangler.jsonc` and commit the result. Never edit the file by hand, and don't add `@cloudflare/workers-types`. CI fails when the file is stale. `vp check` skips the file on purpose.
- Tests run inside workerd through `@cloudflare/vitest-plugin`, with the top-level (testnet) bindings. Import test APIs from `vite-plus/test`, and reach the Worker through `exports.default.fetch` from `cloudflare:workers`.
- Don't add `vitest` as a dependency, because `vite-plus` bundles it. `pnpm-workspace.yaml` pins it through the catalog and a `vitest@*` override, so the plugin and `vp test` share one copy. After you upgrade `vite-plus`, set that pin to the version `vp toolchain vitest` reports.
- The top-level `wrangler.jsonc` config is the dev Worker on testnet. `env.production` is the mainnet Worker. Keep the two networks' settings apart. Deploy only through `vp run deploy:dev` or `vp run deploy:production`. The environment is fixed at build time, so a bare `wrangler deploy` ships whatever was built last.
- Never commit secrets. Local secrets go in `coordinator/.dev.vars`, which git ignores; see `.dev.vars.example`. Deployed secrets go through `vp exec wrangler secret put <NAME> [--env production]`.

<!--VITE PLUS START-->

# Using Vite+, the Unified Toolchain for the Web

This project is using Vite+, a unified toolchain built on top of Vite, Rolldown, Vitest, tsdown, Oxlint, Oxfmt, and Vite Task. Vite+ wraps runtime management, package management, and frontend tooling in a single global CLI called `vp`. Vite+ is distinct from Vite, and it invokes Vite through `vp dev` and `vp build`. Run `vp help` to print a list of commands and `vp <command> --help` for information about a specific command.

Docs are local at `node_modules/vite-plus/docs` or online at https://viteplus.dev/guide/.

## Built-in Commands vs Scripts

`vp <name>` runs a built-in command. `vp run <name>` runs a `package.json` script or a `vite.config.ts` task. Scripts cannot overwrite built-ins, so `vp dev` and `vp run dev` may do different things. Check `package.json` and `vite.config.ts` first, and run `vp run <name>` when the project defines a script or task with that name.

## Tool Versions

Run `vp toolchain` to show versions and relationships in the active Vite+
release. Add a tool name to select part of the graph. For example, run
`vp toolchain vite`. Use `--global` to ignore the local `vite-plus` package. Use
`vp why <package>` to show the package-manager dependency graph.

## Review Checklist

- [ ] Run `vp install` after pulling remote changes and before getting started.
- [ ] Run `vp check` and `vp test` to format, lint, type check and test changes.
- [ ] Check if there are `vite.config.ts` tasks or `package.json` scripts necessary for validation, run via `vp run <script>`.
- [ ] If setup, runtime, or package-manager behavior looks wrong, run `vp env doctor` and include its output when asking for help.

<!--VITE PLUS END-->
