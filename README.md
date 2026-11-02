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

- **Content chunks** are FastCDC-chunked, encrypted, and stored immutably on 0G's content-addressed log layer.
- **The filesystem namespace** (directory tree + metadata + chunk maps) lives as a mutable manifest on 0G's KV layer.
- **Reads** fetch byte ranges on demand through 0G's Hot Storage fast path, decrypt in RAM, and serve — never touching disk.
- **Writes** land in an in-RAM buffer, then flush as new encrypted chunks plus a manifest update, which other devices pick up to sync.

Because chunks are content-addressed and immutable, versioning and drive forks come essentially for free.

## Platforms

| Platform | Mount backend | Status |
| :-- | :-- | :-- |
| macOS | NFS/FSKit userspace server (no kext, no reboot) | In progress |
| Linux | libfuse | Planned |
| Windows | WinFSP / ProjectedFS | Later |

## Documentation

See [`SPEC.md`](SPEC.md) for the full technical specification, or visit [proofs.0verlabs.com/docs](https://proofs.0verlabs.com/docs).
