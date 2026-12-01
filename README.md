<div align="center">
  <img height="120x" src="assets/logo.svg" />

  <p>
    <a href="https://slashfs.com"><img alt="Website" src="https://img.shields.io/badge/website-slashfs.com-blue" /></a>
    <a href="https://slashfs.com/docs"><img alt="Docs" src="https://img.shields.io/badge/docs-slashfs.com/docs-blue" /></a>
  </p>
</div>

**slashfs (/fs)** is a zero-disk shared drive for you, your team and your AI agents. Terabytes of files appear as a normal drive on your Mac or in an agent's Linux sandbox, stream on demand over the network, and use zero local disk. Everyone works in the same files at once. It is backed by [0G Storage](https://0g.ai), with client-side end-to-end encryption and on-chain integrity proofs.

## Why slashfs

- **Terabytes of files, zero bytes on disk.** Nothing is persisted locally; data is streamed from 0G and cached only in RAM.
- **Open without downloading first.** Files stream the needed byte ranges on demand instead of pulling the whole file, so large files start opening quickly — bounded by your connection.
- **Verifiable by design.** Every chunk is addressed by its Merkle root and committed on-chain via 0G, so data integrity is backed by cryptographic proofs rather than trust in a provider.
- **Works with the tools you already use.** Finder, editors, git, and coding agents such as Claude Code and Codex see it as a normal drive. No plugins.
- **Private by default.** Client-side E2E encryption; storage nodes and slashfs only ever see ciphertext. Remove someone from a Workspace and they can't read anything written after.
- **Shared and live.** Everyone in a Workspace, and the agents you give access, can write at once. Changes to different files merge, every mount sees new changes within seconds, and every change is a new version.

## How it works

slashfs mounts a userspace file server that the OS talks to like any local drive, then maps reads and writes to 0G Storage:

- **Content** is cut into content-defined chunks, encrypted on your machine, and uploaded to 0G in packs, one transaction per commit.
- **The filesystem tree** (folders, file metadata, chunk lists) is stored as encrypted manifests on 0G too. A small pointer to the latest manifest is the only mutable state.
- **Reads** fetch just the chunks that cover the requested range straight from 0G storage nodes, decrypt them in RAM, and serve them, without touching disk.
- **Writes** land encrypted in an in-RAM buffer and are committed to 0G a few seconds later. Every other mount of the Drive picks up the change within seconds. When two writers change the same file, the last commit wins.

Because old manifests are never changed, every commit is a complete version of the drive.

## Platforms

| Platform | Mount backend | Status |
| :-- | :-- | :-- |
| macOS | Loopback NFS server in userspace (no kext, no reboot) | In progress |
| Linux | FUSE 3, in the `slashfs` CLI for agents | In progress |
| Windows | WinFSP / ProjectedFS | Later |

## Development

| Path | What it is |
| :-- | :-- |
| `crates/core` | The engine. No knowledge of NFS or FUSE. |
| `crates/nfs` | The macOS mount adapter (loopback NFSv3). |
| `crates/fuse` | The Linux mount adapter (FUSE 3). |
| `crates/client` | What every Client does beyond the engine: sign-in and Drives. Shared by the CLI and the macOS app. |
| `crates/ffi` | `crates/client` for the macOS app, through UniFFI. |
| `crates/cli` | The `slashfs` binary, a front end over `crates/client`: published for agents on Linux, internal on macOS. |
| `apps/macos/` | The macOS menu bar app. See [its README](apps/macos/README.md). |
| `coordinator/` | The Coordinator, a Cloudflare Worker built with [Vite+](https://viteplus.dev) (`vp`). |
| `spikes/` | Throwaway Phase 0 experiments, outside the Cargo workspace. |

Client (Rust, Apple Silicon):

```sh
cargo run -p slashfs-cli -- --version
cargo fmt --all --check && cargo clippy --workspace --all-targets --locked -- -D warnings && cargo test --workspace --locked
```

The testnet smoke test seeds a small folder into a Drive through the dev Coordinator, reads every
file back in separate runs, then seeds it again to move the Head on. It is a script you run by
hand, not part of CI. It uses your own `slashfs login` session, so sign in first:

```sh
scripts/testnet-smoke.sh
```

The real-mount tests mount a Drive held in RAM over loopback NFS, with no Coordinator. They run
`git clone` of this repository into it, set a Finder tag, and rename and remove files, each
followed by a remount. They are ignored by default, because mounting can show macOS's
network-volume prompt. CI runs them in the `real-mount` job, which doesn't fail the run yet.
Run them by hand, one at a time:

```sh
cargo test -p slashfs-nfs --test real_mount -- --ignored --test-threads=1
```

On Linux the same tests mount with FUSE. They need `/dev/fuse`, and root or `fusermount3` from
the fuse3 package. CI runs them in the `client-linux` job:

```sh
cargo test -p slashfs-fuse --test real_mount -- --ignored --test-threads=1
cargo test -p slashfs-client --test fuse_mount -- --ignored --test-threads=1
```

Set up, seed a folder to the 0G testnet, and read it back in separate runs. The Coordinator pays
for every Commit, so the Mac needs no wallet, only an invited account. `slashfs login` opens the
browser to sign in with Clerk and keeps the session in the macOS Keychain:

```sh
cargo run -q --release -p slashfs-cli -- login
cargo run -q --release -p slashfs-cli -- init Drive
cargo run -q --release -p slashfs-cli -- seed Drive ./some-folder
cargo run -q --release -p slashfs-cli -- cat Drive path/in/folder.txt > out.txt
cargo run -q --release -p slashfs-cli -- mount Drive    # at ~/slashfs/Drive
cargo run -q --release -p slashfs-cli -- status         # from another terminal
cargo run -q --release -p slashfs-cli -- unmount
```

The mount is read-write. A new Drive mounts empty, so you can fill it by saving into it
instead of seeding it. A save returns as soon as it is encrypted in RAM, and is Committed to 0G
a few seconds after the last change. `slashfs status` shows how much is Pending and when the
last Commit happened. `slashfs unmount`, or Ctrl-C in the mount's terminal, waits until
everything saved is Committed; a second Ctrl-C gives up on it. Several Macs can mount and write
to one Drive at once: changes to different files all land, and when two Macs change the same
file, the later Commit wins (ADR-0014). Until Live Sync arrives, a mount shows what other Macs
Commit only after a remount.
Mounting at login belongs to the macOS app, not the CLI (ADR-0013).

The first `init` creates your Master Key and keeps it in the Keychain, showing nothing.
`slashfs recovery-key` shows it as your Recovery Key: 24 words and a code that stand for the
same key. Each Drive's key goes to the Coordinator wrapped under your personal Workspace's key,
which is wrapped under the Master Key, and each Drive's Head lives there too, so commands take
just the Drive name. On another Mac, or if the Keychain item `com.slashfs.master-key` is
deleted, run `slashfs recover` and enter the words or the code.

The testnet Coordinator and its Clerk app are built in. To use another one, override them with
`SLASHFS_COORDINATOR_URL`, `SLASHFS_CLERK_ISSUER` (the Clerk Frontend API URL) and
`SLASHFS_CLERK_CLIENT_ID`. Mainnet's are placeholders until the production Coordinator exists.

### The Linux CLI for agents

An agent's sandbox mounts a Drive with the `slashfs` CLI for Linux. Each `v<version>` tag
publishes static binaries for x86_64 and arm64 on GitHub Releases, built for 0G mainnet; a run
of the `release` workflow by hand builds testnet ones as workflow artifacts. A local build
defaults to testnet, and `--features mainnet` makes it default to mainnet. The CLI signs in only
with an Agent token, which an Admin makes in the macOS app, and has three commands:

```sh
export SLASHFS_AGENT_TOKEN=sfagent1_...
slashfs mount Drive /work/drive    # serves it in the foreground; a read-only Agent's is read-only
slashfs status                     # from another shell
slashfs unmount                    # waits until everything saved is Committed
```

It needs `/dev/fuse` and CA certificates (the `ca-certificates` package). As a user other than
root it also needs `fusermount3`, from the `fuse3` package. Plain Docker needs `--device
/dev/fuse --cap-add SYS_ADMIN`, and on a host with AppArmor, such as Ubuntu, also `--security-opt
apparmor=unconfined`. Without them, `slashfs mount` says what is missing.

Coordinator (from `coordinator/`):

```sh
vp install
vp dev                      # local Worker on testnet settings; GET /health
vp check && vp test
vp run cf-typegen           # regenerate worker-configuration.d.ts after editing wrangler.jsonc
vp run deploy:dev           # Worker slashfs-coordinator-dev, 0G testnet
vp run deploy:production    # Worker slashfs-coordinator, 0G mainnet
```

Testnet and mainnet settings live in separate Cloudflare environments in
`coordinator/wrangler.jsonc`. The environment is fixed at build time, and a bare `wrangler deploy`
ships whatever was built last, so always deploy through the `deploy:*` scripts. Secrets are never committed: use `coordinator/.dev.vars` locally (see
`.dev.vars.example`) and `wrangler secret put` for deployed Workers.

Before a Coordinator can pay for Commits it needs:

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
