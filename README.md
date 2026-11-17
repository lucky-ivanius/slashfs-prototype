<div align="center">
  <img height="120x" src="assets/logo.svg" />

  <p>
    <a href="https://slashfs.com"><img alt="Website" src="https://img.shields.io/badge/website-slashfs.com-blue" /></a>
    <a href="https://slashfs.com/docs"><img alt="Docs" src="https://img.shields.io/badge/docs-slashfs.com/docs-blue" /></a>
  </p>
</div>

**slashfs (/fs)** is a zero-disk virtual drive. Terabytes of files appear as a normal drive on your machine, stream on demand over the network, and use zero local disk — backed by [0G Storage](https://0g.ai) with client-side end-to-end encryption and on-chain integrity proofs.

## Why slashfs

- **Terabytes of files, zero bytes on disk.** Nothing is persisted locally; data is streamed from 0G and cached only in RAM.
- **Open without downloading first.** Files stream the needed byte ranges on demand instead of pulling the whole file, so large files start opening quickly — bounded by your connection.
- **Verifiable by design.** Every chunk is addressed by its Merkle root and committed on-chain via 0G, so data integrity is backed by cryptographic proofs rather than trust in a provider.
- **Works with the apps you already use.** Finder, Excel, Blender, Premiere, editors, and AI agents see it as a normal drive. No plugins.
- **Private by default.** Client-side E2E encryption; storage nodes only ever see ciphertext.
- **Persistent, synced, versioned.** Save on one machine, see it on another in seconds. Every change is a new version.

## How it works

slashfs mounts a userspace file server that the OS talks to like any local drive, then maps reads and writes to 0G Storage:

- **Content** is cut into content-defined chunks, encrypted on your machine, and uploaded to 0G in packs, one transaction per commit.
- **The filesystem tree** (folders, file metadata, chunk lists) is stored as encrypted manifests on 0G too. A small pointer to the latest manifest is the only mutable state.
- **Reads** fetch just the chunks that cover the requested range straight from 0G storage nodes, decrypt them in RAM, and serve them, without touching disk.
- **Writes** land encrypted in an in-RAM buffer and are committed to 0G a few seconds later. Mount the drive on another machine and it's there.

Because old manifests are never changed, every commit is a complete version of the drive.

## Platforms

| Platform | Mount backend | Status |
| :-- | :-- | :-- |
| macOS | Menu bar App over a loopback NFS server in userspace (no kext, no reboot) | In progress |
| Linux | libfuse | Planned |
| Windows | WinFSP / ProjectedFS | Later |

## Development

| Path | What it is |
| :-- | :-- |
| `crates/core` | The engine. No knowledge of NFS. |
| `crates/nfs` | The macOS mount adapter (loopback NFSv3). |
| `crates/cli` | The `slashfs` binary, the CLI. |
| `apps/macos` | The macOS App (SwiftUI). It wraps the CLI bundled inside it (ADR-0013). |
| `fixtures/cli-json` | Recorded `--json` event streams, read by the CLI's tests and the App's tests. |
| `relayer/` | The Relayer, a Cloudflare Worker built with [Vite+](https://viteplus.dev) (`vp`). |
| `spikes/` | Throwaway Phase 0 experiments, outside the Cargo workspace. |

Client (Rust, Apple Silicon):

```sh
cargo run -p slashfs-cli -- --version
cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked
```

The Galileo smoke test seeds a small folder into a Drive through the dev Relayer, reads every
file back in separate runs, then seeds it again to move the Head on. It is a script you run by
hand, not part of CI. It uses your own `slashfs login` session, so sign in first:

```sh
scripts/galileo-smoke.sh
```

The real-mount tests mount a Drive held in RAM over loopback NFS, with no Relayer. They run
`git clone` of this repository into it, set a Finder tag, and rename and remove files, each
followed by a remount. They are ignored by default, because mounting can show macOS's
network-volume prompt. CI runs them in the `real-mount` job, which doesn't fail the run yet.
Run them by hand, one at a time:

```sh
cargo test -p slashfs-nfs --test real_mount -- --ignored --test-threads=1
```

Set up, seed a folder to 0G Galileo, and read it back in separate runs. The Relayer pays for
every Commit, so the Mac needs no wallet, only an invited account. `slashfs login` opens the
browser to sign in with Clerk and keeps the session in the macOS Keychain:

```sh
cargo run -q --release -p slashfs-cli -- login
cargo run -q --release -p slashfs-cli -- session        # are you signed in?
cargo run -q --release -p slashfs-cli -- init Drive
cargo run -q --release -p slashfs-cli -- seed Drive ./some-folder
cargo run -q --release -p slashfs-cli -- cat Drive path/in/folder.txt > out.txt
cargo run -q --release -p slashfs-cli -- mount Drive    # at ~/slashfs/Drive
cargo run -q --release -p slashfs-cli -- status         # from another terminal
cargo run -q --release -p slashfs-cli -- unmount
```

To have a Drive mounted at every login, with no terminal open, install the launchd agent.
It starts the client again if it is killed, and at logout or shutdown it Commits what is
Pending first, or tells you at the next login that it couldn't. One command removes it:

```sh
cargo run -q --release -p slashfs-cli -- agent install Drive
cargo run -q --release -p slashfs-cli -- agent uninstall
```

The agent runs the binary you installed it with, so reinstall it after moving or rebuilding
that binary. A rebuilt binary is a new app to the Keychain, which may ask again before it
lets the agent read your session and Master Key.

The mount is read-write. A new Drive mounts empty, so you can fill it by saving into it
instead of seeding it. A save returns as soon as it is encrypted in RAM, and is Committed to 0G
a few seconds after the last change. `slashfs status` shows how much is Pending and when the
last Commit happened. `slashfs unmount`, or Ctrl-C in the mount's terminal, waits until
everything saved is Committed.

The first `init` creates your Master Key, keeps it in the Keychain, and prints it once as a
24-word Recovery Phrase. Write it down. Each Drive's key goes to the Relayer wrapped under the
Master Key, and each Drive's Head lives there too, so commands take just the Drive name. On
another Mac, or if the Keychain item `com.slashfs.master-key` is deleted, run `slashfs recover`
and enter the phrase.

The Galileo Relayer and its Clerk app are built in. To use another one, override them with
`SLASHFS_RELAYER_URL`, `SLASHFS_CLERK_ISSUER` (the Clerk Frontend API URL) and
`SLASHFS_CLERK_CLIENT_ID`. Mainnet's are placeholders until the production Relayer exists.

Relayer (from `relayer/`):

```sh
vp install
vp dev                      # local Worker on Galileo settings; GET /health
vp check && vp test
vp run cf-typegen           # regenerate worker-configuration.d.ts after editing wrangler.jsonc
vp run deploy:dev           # Worker slashfs-relayer-dev, Galileo testnet
vp run deploy:production    # Worker slashfs-relayer, 0G mainnet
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

See [`SPEC.md`](SPEC.md) for the full technical specification, or visit [slashfs.com/docs](https://slashfs.com/docs).
