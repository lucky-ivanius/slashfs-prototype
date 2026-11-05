<div align="center">
  <img height="120x" src="assets/wordmark.svg" />

  <p>
    <a href="https://proofs.0verlabs.com"><img alt="Website" src="https://img.shields.io/badge/website-proofs.0verlabs.com-blue" /></a>
    <a href="https://proofs.0verlabs.com/docs"><img alt="Docs" src="https://img.shields.io/badge/docs-proofs.0verlabs.com/docs-blue" /></a>
  </p>
</div>

**proofs** (`proof` + `fs`) is a zero-disk virtual drive. Terabytes of files appear as a normal drive on your machine, stream on demand over the network, and use zero local disk — backed by [0G Storage](https://0g.ai) with client-side end-to-end encryption and on-chain integrity proofs.

## Why proofs

- **Terabytes of files, zero bytes on disk.** Nothing is persisted locally; data is streamed from 0G and cached only in RAM.
- **Open without downloading first.** Files stream the needed byte ranges on demand instead of pulling the whole file, so large files start opening quickly — bounded by your connection.
- **Verifiable by design.** Every chunk is addressed by its Merkle root and committed on-chain via 0G, so data integrity is backed by cryptographic proofs rather than trust in a provider.
- **Works with the apps you already use.** Finder, Excel, Blender, Premiere, editors, and AI agents see it as a normal drive. No plugins.
- **Private by default.** Client-side E2E encryption; storage nodes only ever see ciphertext.
- **Persistent, synced, versioned.** Save on one machine, see it on another in seconds. Every change is a new version.

## How it works

proofs mounts a userspace file server that the OS talks to like any local drive, then maps reads and writes to 0G Storage:

- **Content** is cut into content-defined chunks, encrypted on your machine, and uploaded to 0G in packs, one transaction per commit.
- **The filesystem tree** (folders, file metadata, chunk lists) is stored as encrypted manifests on 0G too. A small pointer to the latest manifest is the only mutable state.
- **Reads** fetch just the chunks that cover the requested range straight from 0G storage nodes, decrypt them in RAM, and serve them, without touching disk.
- **Writes** land encrypted in an in-RAM buffer and are committed to 0G a few seconds later. Mount the drive on another machine and it's there.

Because old manifests are never changed, every commit is a complete version of the drive.

## Platforms

| Platform | Mount backend | Status |
| :-- | :-- | :-- |
| macOS | Loopback NFS server in userspace (no kext, no reboot) | In progress |
| Linux | libfuse | Planned |
| Windows | WinFSP / ProjectedFS | Later |

## Development

| Path | What it is |
| :-- | :-- |
| `crates/core` | The engine. No knowledge of NFS. |
| `crates/nfs` | The macOS mount adapter (loopback NFSv3). |
| `crates/cli` | The `proofs` binary. |
| `relayer/` | The Relayer, a Cloudflare Worker built with [Vite+](https://viteplus.dev) (`vp`). |
| `spikes/` | Throwaway Phase 0 experiments, outside the Cargo workspace. |

Client (Rust, Apple Silicon):

```sh
cargo run -p proofs-cli -- --version
cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked
```

The build needs `protoc`, because the 0G SDK's libp2p dependency compiles `.proto` files. If
Homebrew's `protoc` fails with a missing abseil library, download a standalone release and set
`PROTOC` to its `bin/protoc`. Always build with `--locked`: the SDK pulls a yanked crate
(`core2`) that Cargo resolves only from the committed `Cargo.lock`.

Seed a folder to 0G Galileo and read a file back in a separate run. The Relayer pays for every
Commit, so the Mac needs no wallet, only an invited account. `proofs login` opens the browser to
sign in with Clerk and keeps the session in the macOS Keychain:

```sh
cargo run -q --release -p proofs-cli -- login
HEAD=$(cargo run -q --release -p proofs-cli -- seed ./some-folder)
cargo run -q --release -p proofs-cli -- cat "$HEAD" path/in/folder.txt > out.txt
```

The Galileo Relayer and its Clerk app are built in. To use another one, override them with
`PROOFS_RELAYER_URL`, `PROOFS_CLERK_ISSUER` (the Clerk Frontend API URL) and
`PROOFS_CLERK_CLIENT_ID`. Mainnet's are placeholders until the production Relayer exists.
Reads need no sign-in.

The Head holds the Drive Key, so keep it private. Pass `--network memory` to `seed` to try the
engine offline; nothing it writes outlives the process.

Relayer (from `relayer/`):

```sh
vp install
vp dev                      # local Worker on Galileo settings; GET /health
vp check && vp test
vp run cf-typegen           # regenerate worker-configuration.d.ts after editing wrangler.jsonc
vp run deploy:dev           # Worker proofs-relayer-dev, Galileo testnet
vp run deploy:production    # Worker proofs-relayer, 0G mainnet
```

Galileo and mainnet settings live in separate Cloudflare environments in
`relayer/wrangler.jsonc`. The environment is fixed at build time, and a bare `wrangler deploy`
ships whatever was built last, so always deploy through the `deploy:*` scripts. Secrets are never committed: use `relayer/.dev.vars` locally (see
`.dev.vars.example`) and `wrangler secret put` for deployed Workers.

Before a Relayer can pay for Commits it needs:

- `SPONSOR_PRIVATE_KEY` as a secret: the funded sponsor wallet that sends every 0G
  transaction. It exists nowhere else.
- A Clerk instance with restricted sign-up, so only invited people get accounts. Put its
  publishable key in `CLERK_PUBLISHABLE_KEY` in `wrangler.jsonc`, and its secret key in the
  `CLERK_SECRET_KEY` secret. Both are under **Configure > API keys** in the Clerk Dashboard.
- An OAuth application for the CLI, under **Configure > OAuth applications**. It must be a
  public client, require PKCE, allow the `offline_access` scope, and redirect to
  `http://127.0.0.1/callback`. Put its client ID in `CLERK_OAUTH_CLIENT_ID` in
  `wrangler.jsonc`, then rerun `vp run cf-typegen`. The CLI signs in with the same client ID.

## Documentation

See [`SPEC.md`](SPEC.md) for the full technical specification, or visit [proofs.0verlabs.com/docs](https://proofs.0verlabs.com/docs).
