# Technical Specification: Zero-Disk Virtual Drive on 0G Storage

> Status: v2 (macOS-first). Supersedes v1 (FUSE/relayer draft).
> Product shape: terabytes of files that appear as a normal drive, open instantly over the
> network, and use zero local disk, backed by **0G Storage** with client-side E2E encryption.

---

## 1. Product Vision

A single persistent drive that mounts on the user's machine and behaves like a normal local
disk, while all data actually lives in 0G Storage.

Headline promises (the marketing, and the engineering bar):
- **Terabytes of files, zero bytes on disk.** Nothing is persisted to the local disk; data is
  streamed from 0G and cached only in RAM.
- **Instant open.** Files open immediately by streaming the needed byte ranges on demand,
  rather than downloading the whole file first. (Honestly: perceived-instant, bounded by the
  user's internet connection — acceptable and good as a marketing claim.)
- **Works with the apps you already use.** Finder, Excel, Blender, Premiere, editors, and AI
  agents see it as a normal drive. No plugins.
- **Private by default.** Client-side E2E encryption; 0G storage nodes only ever see ciphertext.
- **Persistent, synced, versioned.** Save on one machine, see it on another in seconds. Every
  change is a new version (0G's content-addressed model gives this for free).

Non-goals (v2): Windows (comes later), true multi-writer real-time conflict resolution
(we do last-writer-wins + versioning first).

---

## 2. The macOS Mount Decision (and why)

Three ways to present a userspace filesystem as a drive on macOS. We evaluated all three
against the product promises above.

| Approach | Kext / reboot / security downgrade | Arbitrary mount path | True zero-disk | On-demand range reads | Apple-sanctioned |
| :-- | :-- | :-- | :-- | :-- | :-- |
| **macFUSE** | **Yes — kext, Recovery reboot, Reduced Security** | Yes | Yes | Yes | Declining (legacy kext) |
| **File Provider** (`NSFileProviderReplicatedExtension`) | No | **No** (`~/Library/CloudStorage/`) | **No** (system-managed on-disk replica) | Opt-in only | Yes (best Finder UX) |
| **NFS / FSKit userspace server** (FUSE-T style) | No | Yes | **Yes** | Yes | Gray area |

### Decision: NFS/FSKit userspace file server (FUSE-T style) on macOS.

Rationale tied to the product promises:
- **macFUSE is rejected.** It is a kernel extension. On Apple Silicon the user must boot into
  Recovery (1TR), drop to Reduced Security, enable user-managed kexts, and reboot. That is a
  reboot + a permanent lowering of boot security just to mount a drive — unacceptable UX for a
  product sold on trust. Confirmed by Apple's security guide and the macFUSE wiki.
- **File Provider is rejected for this product** — not because it's bad (it powers OneDrive /
  Dropbox / Google Drive and has the best Finder integration), but because it structurally
  breaks two headline promises:
  - It is a **replicated** model: the OS keeps a **decrypted on-disk replica** under
    `~/Library/CloudStorage/`. That defeats "zero bytes on disk."
  - Domains can only live under `~/Library/CloudStorage/<provider>/` — **no arbitrary mount
    path**. The product must present as a normal drive at a path of its choosing; File
    Provider can't.
  - Byte-range reads require the opt-in `NSFileProviderPartialContentFetching` capability;
    whole-file materialization is the default.
- **NFS/FSKit userspace server (the FUSE-T approach) is selected.** It runs entirely in user
  space, needs **no kext, no reboot, no security downgrade**, mounts at an **arbitrary path**,
  and — critically — the kernel sends read/write/getattr calls to **our** userspace server, so
  **we** decide to serve reads from a RAM cache + 0G range fetch and never touch local disk.
  This is what makes the "zero bytes on disk + normal drive + no extensions" claim
  achievable. (EdenFS and FUSE-T both use NFS-to-kernel on macOS.)

Known tradeoff / risk to own: this is a **gray area**, not an Apple-blessed API surface. It
relies on macOS's NFS client behavior and/or FSKit. A future macOS could change it.
Mitigation: isolate everything behind a `MountAdapter` interface (Section 6) so the macOS
backend can be swapped (e.g. to FSKit proper, or File Provider in a degraded "cached" mode)
without touching the core engine. Track Apple's **FSKit** as the long-term sanctioned target.

Per-platform mount backends:
- **macOS:** NFS/FSKit userspace server (v2 focus).
- **Linux:** libfuse (true zero-disk, arbitrary mount).
- **Windows (later):** WinFSP or ProjectedFS.

---

## 3. 0G Storage as the Backend

Verified capabilities from the 0G Storage client/SDK and docs that this design relies on:

- **Segment-based storage with on-chain Merkle roots.** The Flow contract receives storage
  requests + metadata and maintains the global storage Merkle root. Files are addressed by
  their Merkle **root hash**.
- **Partial retrieval via gateway.** The indexer exposes a RESTful gateway:
  `GET /file?root=<root>` (or `?txSeq=`), and folder-aware `GET /file/{root}/path/to/file`.
  Uploads are **per-segment**: `POST /file/segment` with `{root|txSeq, index, data, proof}`.
  Segment granularity + Merkle proofs are what make on-demand ranged reads feasible.
- **Hot Storage fast path.** A hot-router pre-caches on a hot node for faster downloads, with
  automatic fallback to the regular indexer/node path on a cache miss. This is our primary
  lever for **low time-to-first-byte** (the thing that makes "instant open" feel instant).
- **KV layer with millisecond reads + mutability.** A Key-Value layer sits on top of the
  append-only log layer and supports mutable, queryable state. This is where our **mutable
  filesystem namespace** lives (see 3.1).
- **Client-side encryption built in.** SDK supports AES-256-CTR client-side encryption for
  uploads and KV streams; we layer our own E2EE key management on top.
- **Throughput:** ~30+ MB/s measured on mainnet; good enough for streaming media/large-file
  workflows when combined with hot-path prefetch.

### 3.1 Immutable log + mutable namespace (the core modeling decision)

0G's log layer is **append-only and content-addressed** — a chunk's identity IS its Merkle
root, so you cannot mutate a chunk in place. A real filesystem needs overwrite/rename/delete.
We resolve this the standard way:

- **Content chunks (immutable) -> 0G Log layer.** File data is FastCDC-chunked, each chunk
  E2E-encrypted, uploaded as segments, addressed by root hash. Editing a file produces *new*
  chunks with *new* roots; old chunks remain (this is what gives us free versioning).
- **Filesystem namespace (mutable) -> 0G KV layer.** The directory tree, file metadata, and
  each file's ordered list of `{chunk_root, offset, length, iv}` live in the KV layer as the
  **manifest**. A "write" ultimately = upload new encrypted chunks, then update the KV manifest
  entry to point at them. Sync across devices = other clients read the updated KV manifest.
- **Versioning / fork.** Because chunks are content-addressed and immutable, a version is just a
  prior manifest; forking a whole drive is copying a manifest pointer, not bytes.

---

## 4. Architecture

```
+--------------------------------------------------------------------------------+
|                               LOCAL HOST (macOS)                               |
|                                                                                |
|   Finder / Apps / AI Agents                                                    |
|            |  (open, read, write, stat — normal POSIX/VFS)                     |
|            v                                                                   |
|   macOS kernel NFS client  ---- loopback NFS/FSKit ---->  Userspace Mount Srv  |
|            (mounts drive at arbitrary path, no kext)              |            |
|                                                                  v             |
|                                                     +--------------------------+|
|                                                     |      CORE ENGINE (RAM)   ||
|                                                     |  - VFS state machine     ||
|                                                     |  - Manifest cache (tree) ||
|                                                     |  - LRU chunk cache (RAM) ||
|                                                     |  - FastCDC chunker       ||
|                                                     |  - E2EE (AES-256)        ||
|                                                     |  - Write ring-buffer     ||
|                                                     |  - Prefetcher            ||
|                                                     +------------+-------------+|
|                                                                  |             |
|   E2EE key: macOS Keychain (auto) + recovery phrase (any mgr)    |             |
+------------------------------------------------------------------|-------------+
                              [Read path]                     [Write path]
                                   |                                |
                    GET /file?root=... (ranged)         POST /file/segment (+proof)
                    via Hot Storage router (fast)        + KV manifest update
                                   |                                |
                                   v                                v
+--------------------------------------------------------------------------------+
|                               0G STORAGE NETWORK                                |
|   Log layer: immutable E2E-encrypted FastCDC chunks (addressed by Merkle root)  |
|   KV  layer: mutable, encrypted filesystem manifest (tree + chunk maps)         |
|   Flow contract: global Merkle root / on-chain commitment                       |
+--------------------------------------------------------------------------------+
            ^ on-chain submission (optional Relayer for gas sponsorship, Section 7)
```

---

## 5. Data Flow

### 5.1 Mount & cold start
1. User signs in; client fetches the E2EE master key from the macOS Keychain (or prompts for
   the recovery phrase on a new device).
2. Client reads the **root manifest** from the 0G KV layer, decrypts it, builds the in-RAM
   directory tree. No file *contents* are fetched yet.
3. Client starts the userspace NFS/FSKit server and issues the mount. The drive appears at the
   chosen path. Enumeration is served from the manifest — so browsing is instant and downloads
   nothing.

### 5.2 Read (instant open)
1. App opens a file -> kernel issues `read(offset, len)` to our server.
2. Engine maps the range to chunk(s) via the manifest. If a chunk is in the RAM LRU cache,
   serve immediately.
3. On miss: `GET /file?root=<chunk_root>` through the **Hot Storage router** (low TTFB),
   decrypt in RAM, serve the requested bytes, insert into LRU. **Nothing is written to disk.**
4. Prefetcher reads ahead sequentially (and uses app-specific heuristics, e.g. media/scrub
   patterns) to keep perceived latency low.

### 5.3 Write
1. `write(offset, data)` lands in the in-RAM write ring-buffer; the call is acknowledged with
   sub-ms latency. Reads of not-yet-flushed ranges are served from this buffer (read-through).
2. Background workers FastCDC-chunk dirty regions, AES-256-encrypt each chunk in RAM.
3. Chunks upload to 0G via `POST /file/segment` with Merkle proofs. On confirmation, the engine
   updates the **KV manifest** to point the file's affected ranges at the new chunk roots, then
   drops the bytes from the RAM buffer.
4. Other devices on the same drive observe the KV manifest change and refresh their view (sync).

### 5.4 Sync, versioning, fork
- Sync = re-read changed KV manifest entries; content-addressing means unchanged chunks are
  never re-fetched.
- Version = retained prior manifest snapshot (chunks are immutable, so old versions stay valid).
- Fork a drive = copy a manifest pointer; zero bytes copied.

---

## 6. Core Engine & the MountAdapter abstraction

The pipeline (manifest, FastCDC, E2EE, caches, 0G client) is **platform-independent**. Only the
OS surface differs, behind one interface:

```
MountAdapter (per-platform)
  enumerate(dir)            -> items from manifest
  getattr(path)             -> metadata
  read(path, off, len)      -> bytes   (RAM cache -> 0G ranged fetch)
  write(path, off, bytes)   -> ack     (RAM ring-buffer)
  flush/commit(path)        -> upload chunks + update KV manifest
  unlink / rename / mkdir   -> KV manifest mutation

Implementations:
  macOS  : NFS/FSKit userspace server  (v2)
  Linux  : libfuse
  Windows: WinFSP / ProjectedFS        (later)
```

Only the macOS adapter carries the NFS/FSKit gray-area risk; swapping it (e.g. to File Provider
"cached" mode or native FSKit) does not touch the engine.

---

## 7. Auth, Billing, Keys, and the Relayer

- **Identity & billing:** Clerk (OAuth / passkeys / JWT, subscription + quota tiers). Short-lived
  JWT authenticates client -> backend calls.
- **E2EE key management:**
  - Random 256-bit master key generated client-side on first setup.
  - Stored in **macOS Keychain** for seamless auto-mount.
  - A human-readable **recovery phrase** is shown once; the user saves it in any password
    manager (1Password, iCloud Keychain, Bitwarden). *(No first-party 1Password integration
    implied — manager-agnostic.)*
  - New-device flow: sign in with Clerk (restores subscription) + enter recovery phrase
    (restores data access + repopulates Keychain).
- **Relayer (gas sponsorship) — optional but recommended:** 0G writes require on-chain Flow
  submissions and gas. To keep a Web2 UX (no wallet, no gas for the end user), a backend Relayer
  verifies the Clerk JWT + quota, then signs/sponsors the 0G Chain submission from a sponsor
  wallet over dedicated RPC. This also sidesteps public RPC rate limits. Encrypted chunk
  payloads stream directly to 0G; only the commitment goes through the Relayer.

---

## 8. Honesty notes on the marketing claims

- **"Zero bytes on disk":** True for data content on macOS/Linux with this architecture (RAM
  cache only). Be precise internally that app-managed temp files, swap, and memory pressure are
  OS behaviors outside our control; the claim is about *our* storage of drive data.
- **"Instant open":** Perceived-instant via ranged reads + hot-path prefetch, **bounded by the
  user's connection**. Good and fair as marketing; set expectations for very large first reads
  over slow links.
- **"Private / zero-knowledge":** Storage nodes only ever see ciphertext; the key never leaves
  the client. Accurate.

---

## 9. Technical Requirements

| Module | Strategy / Technology |
| :--- | :--- |
| **macOS mount** | **NFS/FSKit userspace server (FUSE-T style)** — no kext, no reboot, arbitrary path, zero-disk |
| **Linux mount** | libfuse |
| **Windows mount (later)** | WinFSP / ProjectedFS |
| **Storage backend** | **0G Storage** — Log layer (immutable chunks) + KV layer (mutable manifest) + Hot Storage fast path |
| **Retrieval** | 0G indexer gateway `GET /file?root=...` ranged, via Hot Storage router for low TTFB |
| **Ingestion** | `POST /file/segment` with Merkle proofs; KV manifest update on confirm |
| **Chunking** | FastCDC (~2 MiB target), content-addressed |
| **Encryption (E2EE)** | Client-side AES-256 (align with 0G SDK AES-256-CTR) or XChaCha20-Poly1305 |
| **Caching** | RAM-only LRU chunk cache + in-RAM manifest; **nothing on disk** |
| **Writes** | In-RAM ring-buffer (adaptive size), batched chunk upload + KV manifest commit |
| **Auth & billing** | Clerk (JWT, subscriptions, quotas) |
| **Gas / on-chain** | Optional Relayer with sponsored wallet + dedicated 0G RPC |
| **Key persistence** | macOS Keychain (primary) + manager-agnostic recovery phrase (backup) |

---

## 10. Implementation Phases

**Phase 0 — Spikes / de-risking (do these first):**
- Prove NFS/FSKit userspace mount on current macOS (Apple Silicon, no kext, arbitrary path).
- Prove 0G ranged retrieval latency through the Hot Storage router (measure TTFB; this makes or
  breaks "instant open").
- Prove KV-layer manifest read/write latency for a realistic directory tree.

**Phase 1 — Read-only drive on 0G:**
- Core engine: manifest model, RAM LRU chunk cache, 0G ranged fetch + decrypt.
- macOS NFS/FSKit mount adapter; enumerate + read.
- Clerk auth + Keychain key management + recovery phrase.

**Phase 2 — Writes, sync, versioning:**
- RAM write ring-buffer, FastCDC + E2EE pipeline, segment upload, KV manifest commit.
- Relayer for gas-sponsored on-chain submission.
- Cross-device sync via KV manifest; version snapshots; drive fork.

**Phase 3 — Performance & UX polish:**
- Prefetch heuristics (sequential + app-aware), cache sizing, backpressure.
- Finder niceties (sizes, icons, progress), offline/error states.
- Linux libfuse adapter.

**Later:** Windows (WinFSP/ProjectedFS), team workspaces / shared drives, search.
