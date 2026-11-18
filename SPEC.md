# Technical Specification: slashfs MVP

> Status: v3 (MVP). Supersedes v2. Decisions are recorded in [`docs/adr/`](docs/adr/) and
> terms are defined in [`GLOSSARY.md`](GLOSSARY.md); this document uses the glossary's terms.

---

## 1. Product and MVP scope

slashfs is a zero-disk virtual drive. A Drive mounts on the user's Mac like a normal disk, while
its encrypted content lives on 0G Storage and is only ever held locally in RAM.

The MVP proves these promises on macOS:

- **Zero bytes on disk.** Drive content and metadata are never written to local disk by slashfs.
- **Open without downloading first.** Reads fetch only the Chunks that cover the requested range.
- **Private by default.** Everything leaving the Mac is encrypted with keys only the user holds.
- **Persistent across machines.** Files saved on one Mac are there when the Drive is mounted on
  another Mac.

**Audience:** a closed alpha of about 5–20 invited users. Sign-in is invite-only, there is no
billing, and every user has a 100 GiB quota.

**How users use it:** the macOS App, a menu bar App, is how alpha users sign in, set up, and
mount their Drives. The CLI stays for development and advanced users. The App wraps the CLI
([ADR-0013](docs/adr/0013-apps-wrap-the-cli.md)).

**Out of scope for the MVP:** live sync between Macs that are mounted at the same time, a
version browser, Drive fork, garbage collection, storage renewal, Linux, Windows.

## 2. Decisions

| Area | Decision | Record |
| :-- | :-- | :-- |
| macOS mount | Loopback NFSv3 server written in Rust, mounted with `mount_nfs` | [ADR-0001](docs/adr/0001-loopback-nfs-mount-on-macos.md) |
| Encryption | XChaCha20-Poly1305 per Chunk; keyed BLAKE3 Chunk IDs; dedup within a Drive only | [ADR-0002](docs/adr/0002-chunk-encryption-and-dedup.md) |
| Namespace | Encrypted Manifests on 0G's log layer; Head in a Cloudflare Durable Object; no 0G KV | [ADR-0003](docs/adr/0003-manifest-files-and-durable-object-head.md) |
| Uploads | Chunks and Manifest nodes travel in Packs, one 0G transaction per Commit | [ADR-0004](docs/adr/0004-chunks-uploaded-in-packs.md) |
| Durability | Saved means encrypted in RAM; Commit follows within seconds | [ADR-0005](docs/adr/0005-saved-means-encrypted-in-ram.md) |
| Manifest references | References into the same Commit count Packs back from the referring node | [ADR-0006](docs/adr/0006-pack-relative-manifest-references.md) |
| 0G client | Own minimal client in `crates/zg`, no SDK or `ethers` | [ADR-0007](docs/adr/0007-own-minimal-0g-client.md) |
| Drive names | Sealed with the wrapped Drive Key; ownership in the Drive's Durable Object | [ADR-0009](docs/adr/0009-drive-names-sealed-with-the-wrapped-drive-key.md) |
| Gas | The Relayer pays for every 0G transaction from one sponsor wallet | §4.2 |
| Identity | Clerk, invite-only | §4.2 |
| Concurrency | One Writer Lease per Drive, held per mount and checked on every Head move; other Macs mount read-only | [ADR-0011](docs/adr/0011-writer-lease-held-per-mount-and-checked-on-head-moves.md) |
| Networks | Development on Galileo testnet; alpha on 0G mainnet | — |
| Apps | Each App wraps the bundled CLI through its JSON output; mounts run only in launchd jobs; one binary, inside the App bundle | [ADR-0013](docs/adr/0013-apps-wrap-the-cli.md) |

## 3. Architecture

```
+------------------------------- Mac (Apple Silicon, macOS 14+) -------------------------------+
|  slashfs.app (SwiftUI menu bar) --- runs `slashfs --json`, reads JSON events ---> CLI         |
|        (never serves a mount, never touches Drive files; mounts are launchd jobs)             |
|                                                                                               |
|  Finder / apps / agents                                                                       |
|        | POSIX file calls                                                                     |
|  macOS kernel NFS client --- localhost NFSv3 ---> slashfs client (Rust, launchd agent)         |
|                                                     - NFS server (nfsserve)                   |
|                                                     - Manifest tree (RAM)                     |
|                                                     - read cache, read-ahead (RAM)            |
|                                                     - Pending buffer (RAM, encrypted)         |
|                                                     - FastCDC, XChaCha20-Poly1305, Packs      |
|  macOS Keychain: Master Key                         |                     |                   |
+-----------------------------------------------------|---------------------|-------------------+
                       Pack segments up / down      |                     | HTTPS (Clerk JWT)
                       (storage node RPC)           v                     v
+------------------- 0G Storage ----------------------+   +------- Cloudflare: Relayer -------------+
|  storage nodes: Packs (ciphertext) in 256 KiB        |   |  Worker (TypeScript, Vite+)             |
|  segments; indexer: node discovery                   |   |  Durable Object per Drive: Head,        |
|  Flow contract: one submission per Commit  <---------+---|    Writer Lease, wrapped Drive Key      |
+------------------------------------------------------+   |  Durable Object: sponsor wallet nonces |
                                                           |  quota per user                        |
                                                           +----------------------------------------+
```

## 4. Components

### 4.1 Client (Rust)

One Cargo workspace:

- `crates/core`: Chunking, encryption, Packs, the Manifest tree, the read cache, the Pending
  buffer, the Commit pipeline, the 0G storage adapter and the Relayer client. It has no
  knowledge of NFS.
- `crates/zg` (package `slashfs-zg`, arrives after #7): the 0G client. It computes the 0G
  Merkle tree (Pack root, submission `nodes`, segment proofs) and the shard config, and talks
  async JSON-RPC to storage nodes and the indexer. It knows only 0G concepts, nothing about
  Packs, Drives or the Relayer.
- `crates/nfs`: the `MountAdapter` for macOS, built on `nfsserve`.
- `crates/cli`: the `slashfs` binary (`login`, `session`, `init`, `recover`,
  `drive list`, `mount`, `unmount`, `status`, `agent`, and the development commands `seed`
  and `cat`) and the `launchd` agent that keeps a Drive mounted (§5.7). Commands name a Drive; the Head comes from the Relayer and
  the keys from the Keychain. With `--json`, every command writes versioned JSON events to
  stdout, which is the App's only interface to it (§4.3).

The 0G storage adapter reads and commits only through `crates/zg`, which replaced the official
Rust SDK and `ethers` ([ADR-0007](docs/adr/0007-own-minimal-0g-client.md)). The client signs
nothing, holds no wallet or private key, and needs no EVM RPC endpoint. The SDK is still used
outside the workspace, by `tools/zg-golden`, to write `crates/zg`'s golden-vector fixtures.

### 4.2 Relayer (TypeScript on Cloudflare)

A Vite+ project (`vp`) using `@cloudflare/vite-plugin` and Wrangler, under `relayer/`. It never
sees plaintext or unwrapped keys. It provides:

- **Sign-in check:** verifies the Clerk access token on every call; only invited accounts
  pass. `slashfs login` signs in through Clerk's OAuth (authorization code with PKCE, a
  loopback redirect) and keeps the session in the macOS Keychain. The Relayer verifies the
  access token with Clerk's SDK (`@clerk/hono`): its signature against the instance's keys,
  its type and its expiry. It then checks the token was issued to the slashfs OAuth
  application, because every OAuth application on the instance gets tokens signed with the
  same keys. Clerk's restricted sign-up mode keeps the invite list: only invited people can
  create an account, so every valid token belongs to one.
- **Quota:** counts uploaded Pack bytes per user and rejects submissions over 100 GiB. It
  counts the sectors in each Pack's `nodes`, which is what the Flow contract charges for, and
  never trusts the `length` the client sends.
- **Pack submission:** one call per Commit.
  - *Request:* the Drive ID, plus a list of Packs, each with its `length` and `nodes` (the
    subtree roots and heights of the 0G Merkle tree). The client computes `nodes`, because the
    Relayer never sees Pack bytes, and a root and size alone can't be submitted.
  - *Relayer's job:* check sign-in and quota, then build each Flow `Submission`. It sets `tags`
    to the Drive ID and `submitter` to the sponsor wallet, so the client sets neither. It sends
    all of the Commit's Packs in one `batchSubmit` from the sponsor wallet. A single Durable
    Object assigns wallet nonces one at a time, because concurrent transactions from one
    wallet otherwise collide.
  - *Response:* the transaction hash, plus each Pack's sequence number, read from the
    transaction's `Submit` events.
  - *Quota:* charged before the transaction is sent, and refunded if the node refuses it or
    it reverts. If the send's reply is lost, the charge stays and the Relayer waits for the
    receipt, because the transaction may land. A refusal sends nothing.
  - *Ownership:* the Relayer refuses a Commit to a Drive the caller does not own, before it
    charges or sends anything, so only the owner's Packs carry a Drive's tag.
- **Drive state** (one Durable Object per Drive): the account that owns it, the Head, the
  Writer Lease, and the Drive Key wrapped under the Master Key. It acts only for the owner; a
  Drive another account owns answers like one that doesn't exist. A per-user Durable Object
  lists the user's Drive IDs, at most 100 (ADR-0009).
  - `POST /v1/drives` creates a Drive from its ID and wrapped key, with no Head. A retry with
    the same body changes nothing; an ID in use is refused.
  - `GET /v1/drives` lists the caller's Drives, each with its wrapped key and Head.
    `GET /v1/drives/:driveId` reads one.
  - `PUT /v1/drives/:driveId/head` moves the Head by compare-and-swap. The body names the
    Writer Lease holder, the Head the Commit started from (`null` before the first Commit)
    and the new Head. If the holder does not hold the lease, the Relayer refuses with
    `not_lease_holder`. If the Head has moved on, it refuses with `head_moved` and the
    current Head. Either way it changes nothing.
  - `PUT /v1/drives/:driveId/lease` claims or renews the Writer Lease for the holder in the
    body, or with `takeOver` asks the device holding it to hand it over (§5.6). It answers
    `held` (with `handOver` when another device is waiting), `elsewhere` or `waiting`, with
    the time left on the holder's lease and the current Head.
  - `DELETE /v1/drives/:driveId/lease/:holder` lets the lease go. A device waiting to take
    it over gets it at once.

### 4.3 App (Swift, macOS)

A SwiftUI menu bar App in `apps/macos/`, with windows for onboarding and settings, using AppKit
only where SwiftUI falls short. It targets macOS 14 and Apple Silicon, and its Xcode project is
generated by XcodeGen. It wraps the CLI ([ADR-0013](docs/adr/0013-apps-wrap-the-cli.md)):

- **One binary.** The App bundle carries the only `slashfs` binary. The CLI on `PATH` is a
  symlink to it, made by the App's "Install command-line tool" action or by the Homebrew cask.
- **JSON contract.** The App runs the CLI with `--json --network <network>` and reads
  newline-delimited events, each with `"v": 1`: `progress`, command-specific events
  (`open_url`, `recovery_phrase`), then a `result` or an `error` with a stable code. It refuses a
  CLI whose major version it does not know. Release builds use mainnet and debug builds
  Galileo; the App has no network picker.
- **What it does.** Sign-in, first setup with the Recovery Phrase, recovery, making a Drive,
  listing Drives, mount and unmount, take-over, status, the "Mount at login" switch per Drive,
  and uninstalling. `seed` and `cat` stay CLI-only.
- **Sign-in.** `login --json` sends the sign-in URL as an `open_url` event; the App opens it in
  the default browser and waits, with Cancel, which kills the CLI. The CLI gives up after 5
  minutes. Sign-in itself stays in the CLI (§4.2). `session --json` tells the App whether this
  Mac is signed in, so it opens onboarding when it isn't.
- **Recovery Phrase.** `init --json` sends it as one `recovery_phrase` event, only when it makes
  the Master Key. The App shows it once in a numbered grid with no Copy button and no text
  selection. The user types back 3 words chosen at random before going on, and the App drops
  the phrase when the sheet closes. `recover --json` reads the phrase from stdin, never from
  its arguments. A refused phrase ends with `invalid_recovery_phrase`, whose `word` field gives
  the place of a word that isn't a Recovery Phrase word, or `wrong_recovery_phrase`. No other
  event or message repeats the phrase or any word of it.
- **Mounting.** The App never serves a mount. Every mount it starts is a launchd job (§5.7), so
  quitting or crashing the App leaves Drives mounted.
- **Drives.** `drive list --json` lists the user's Drives on the network, each with whether it is
  mounted here and whether "Mount at login" is on, so the menu shows unmounted Drives too. The
  App lists them each time the menu opens.
- **Status.** The App runs `status --json --watch` while its menu or a window is open, and
  refreshes every 10 s otherwise. The watch sends a `status` event at once and another on each
  change, and stops when it is killed or the App that started it has gone. The App never
  opens, lists or stats anything on a Drive, which would set off macOS's network-volume prompt
  for the App (ADR-0001); "Open in Finder" goes through `NSWorkspace`.
- **Take-over.** A read-only Drive shows "Read-only: another Mac is writing" with "Take over",
  which asks for confirmation and then shows the CLI's progress, up to 2 minutes.
- **Login item and location.** The App registers itself as a login item with
  `SMAppService.mainApp`, on by default. It offers to move itself to `/Applications` and mounts
  from nowhere else. At launch it rewrites any job that points to another binary path.
- **Notifications.** The CLI posts through `UNUserNotificationCenter` under the App's name when it
  runs from inside the bundle, and through `osascript` otherwise. Onboarding asks the user to
  allow the App's notifications once this Mac is signed in.
- **Uninstall.** Settings has "Uninstall slashfs…", which runs `agent uninstall` (Commits what
  is Pending, then unmounts), removes the `PATH` symlink, and offers to delete the session and
  Master Key from the Keychain, warning that the Recovery Phrase is then the only copy.
- **Not sandboxed.** The sandbox blocks `launchctl`, `mount_nfs`, `~/Library/LaunchAgents` and
  loopback NFS. The App uses the hardened runtime and is notarized with a Developer ID.

## 5. Data model and flows

### 5.1 Keys

- The **Master Key** is 256 random bits created on the first Mac. It is shown once as a 24-word
  BIP39 **Recovery Phrase** and stored in the macOS Keychain.
- Each **Drive Key** is 256 random bits, wrapped (encrypted) under the Master Key with
  XChaCha20-Poly1305 and stored in the Drive's Durable Object. The wrapping key is derived
  from the Master Key with HKDF. The wrapped key also seals the Drive's name, and is bound to
  the Drive ID, so it only unwraps for its own Drive (ADR-0009).
- **First setup:** `slashfs init` creates the Master Key, keeps it in the Keychain, makes the
  first Drive, and shows the Recovery Phrase. `slashfs recover` puts the Master Key back from
  the Recovery Phrase, once it is shown to open one of the account's Drives.
- Keys for Chunk encryption, Chunk IDs and Manifest encryption are derived from the Drive Key
  with HKDF, one key per purpose.
- No key rotation in the MVP.

### 5.2 Chunks and Packs

- File content is cut with FastCDC: minimum 256 KiB, average 1 MiB, maximum 4 MiB.
- **Chunk ID** = BLAKE3 of the plaintext, keyed with the Drive's Chunk ID key. If a Chunk ID is
  already in the Drive, the Chunk is not uploaded again.
- Each Chunk is encrypted with XChaCha20-Poly1305 and a random 24-byte nonce.
- A **Pack** is one 0G file holding the encrypted Chunks and Manifest nodes of one Commit. It is
  sized to a 0G padding boundary (power of two, or a multiple of nextPow2/16) and capped at
  64 MiB by default. A Commit that needs more than one Pack submits them in one `batchSubmit`.
- Every Pack upload carries a 0G tag containing the random Drive ID, so the Head can be rebuilt
  from the chain later.

### 5.3 Manifest tree

- The Manifest is a tree of encrypted nodes: one node per folder, plus a Chunk-list node for
  each file.
- Every reference points at a location (Pack transaction sequence number, offset, length).
  References into the same Commit are relative to the Pack that holds the referring node
  ("n Packs back"), because 0G assigns sequence numbers only when the Commit lands. A Commit's
  Packs share one `batchSubmit`, so their sequence numbers are consecutive
  ([ADR-0006](docs/adr/0006-pack-relative-manifest-references.md)).
- A Commit rewrites only the nodes on the paths that changed. The new nodes ride in the same
  Pack as the new Chunks.
- The Head points at the root node.
- Old nodes are never changed, so every past Head is a complete, readable version.

### 5.4 Read

1. On mount, the client fetches the Head from the Relayer, then the Manifest nodes it needs,
   lazily, by folder. Listing a folder never fetches file content.
2. A `read(offset, len)` maps to the Chunks that cover the range.
3. If a Chunk is in the read cache, it is served from RAM.
4. On a cache miss, the client asks the 0G indexer which storage nodes hold each 256 KiB
   segment. It fetches the segments in parallel with `zgs_downloadSegmentByTxSeq`, checks and
   decrypts the Chunk, serves the bytes, and caches the Chunk.
5. Read-ahead fetches the next 4 Chunks when reads are sequential.
6. **Read cache:** an LRU of RAM/8, between 256 MiB and 2 GiB. It halves on a macOS
   memory-pressure WARN and drops to the floor on CRITICAL.
7. **Fetch timeout:** if a Chunk cannot be fetched within 4 s, the read returns `EIO`. In the
   Phase 0 spike macOS never flagged the mount "not responding" for a stall of 8 s or less (the
   earliest flag came at 8.4 s), so every reply must stay well under 8 s. The macOS client
   retries a READ that failed with `EIO` straight away, so a read that needs a fetch whose
   last caller timed out less than 4 s ago waits at most 0.5 s more, not a second 4 s.
   The fetch itself carries on and fills the read cache if it finishes later.

The 0G indexer gateway and Hot Storage are not used. The gateway downloads whole files before
serving them, only serves finalized files, and caps them at 100 MiB. Hot Storage serves whole
files only.

### 5.5 Write and Commit

1. NFS WRITEs are encrypted into the **Pending** buffer, under a random key that exists only in
   the client process, and answered as `FILE_SYNC`. An app's `close()` returns as soon as the
   data is in RAM. Pending bytes are cut into Chunks when they are Committed: a changed file
   keeps every committed Chunk whose bytes did not change, and only the rest is cut again.
2. **Pending buffer cap:** RAM/8, clamped to 256 MiB–1 GiB, not locked in RAM. When the buffer
   is full, the server delays WRITE replies so the app's `write()` waits. It never answers with
   `JUKEBOX` or `NOSPC` for this. A delayed write makes a Commit due at once, unless a failed
   Commit is waiting out its retry delay (5 s up to 60 s), and is released when a Commit lands
   and frees room, so a long copy runs at the upload rate. Pending bytes count until their
   Commit lands, so the cap includes the Commit in flight. A Commit frees its bytes all at
   once, so at a slow upload a reply can wait longer than the roughly 2 s ADR-0001 measured as
   safe; freeing bytes Pack by Pack would shorten that and is not built yet. The count is of
   Pending bytes, not of RAM: if a file is overwritten, cut or deleted while its Commit is in
   flight, the Commit still holds its copy of those bytes until it lands, so RAM can briefly
   pass the cap by that much. If another device has moved the Head, or the mount is quitting,
   no Commit can make room, and the waiting write fails with `EIO` instead of hanging. On memory-pressure WARN the cap and the read cache halve; on
   CRITICAL they drop to their floors (256 MiB each). Bytes already Pending stay when the cap
   drops. Only later writes wait, until Commits bring the buffer under the new cap. The mount
   reads the macOS level (`kern.memorystatus_vm_pressure_level`) once a second.
3. **A Commit starts** when Pending data has been idle for 2 s, or when it reaches 64 MiB. At
   most one Commit per Drive is in flight; new writes collect for the next one.
4. **The Commit pipeline:**
   1. Build the Pack: new Chunks plus the rewritten Manifest nodes.
   2. Compute its 0G Merkle tree locally: the root, the submission `nodes`, and the segment
      proofs.
   3. Send each Pack's `length` and `nodes` to the Relayer, which submits the Commit and
      returns each Pack's sequence number (§4.2).
   4. Upload the segments with their proofs to storage nodes once they have the transaction.
      This is unsigned storage-node RPC and needs no wallet.
   5. Wait until the Pack is finalized.
   6. Move the Head with compare-and-swap against the Head the Commit started from.
5. Rename, delete, truncate and mkdir change only Manifest nodes, and are Committed the same way.
6. macOS metadata files (`._*` AppleDouble files and `.DS_Store`) are stored like any other file,
   so Finder tags and other extended attributes survive a remount. A folder listing leaves out
   each `._<name>` file whose `<name>` is in the same folder, as a local disk shows no such
   files. macOS still opens them by name. An orphaned `._` file stays listed, so the kernel can
   remove it before it removes the folder (ADR-0010). Deleted content stays on 0G: the MVP has
   no garbage collection.
7. `slashfs status` shows Pending bytes and the last Commit. Unmount and quit wait until nothing
   is Pending.
8. **While offline,** writes stay Pending up to the cap; then writes wait. Failed Commits retry
   with a growing delay (5 s up to 60 s), and the waiting writes go through once one lands.

### 5.6 More than one Mac

- The **Writer Lease** for a Drive lives in its Durable Object. Each mount claims it with a
  random holder ID of its own, and the Relayer moves the Head only for the holder
  ([ADR-0011](docs/adr/0011-writer-lease-held-per-mount-and-checked-on-head-moves.md)).
- The Mac holding it mounts read-write and renews it every 30 s. If renewals stop for 2 minutes,
  the lease expires, so a crashed Mac doesn't lock the Drive forever. An expired lease stays
  its holder's until another device claims it. Unmounting lets the lease go once what is
  Pending is Committed, or the user has given up on it.
- Any other Mac mounts read-only (`rdonly`) and sees the Drive as of the Head it read at mount.
  Writes on it fail with `EROFS`. It stays read-only until it is mounted again.
- `slashfs mount --take-over` moves the lease. The old holder sees the request at its next
  renewal, switches to read-only, Commits what is Pending, and only then lets the lease go
  to the new holder, which starts from the Head that Commit made. If the old holder has
  stopped, the new one gets the lease when it expires. The new holder asks every 2 s, and
  its request lapses 10 s after it last asked.
- A holder that finds another device holds the lease (its own expired while it was offline)
  switches to read-only. What it has Pending can't be Committed.
- `slashfs seed` holds and renews the lease while it runs, and refuses a Drive mounted for
  writing elsewhere.
- **New Mac setup:** sign in with Clerk, then enter the Recovery Phrase with `slashfs recover`.
  The Master Key is stored in that Mac's Keychain, and the wrapped Drive Key comes from the
  Durable Object. A wrong phrase opens none of the account's Drives, so nothing is stored.

### 5.7 Mounting at login

- Every mount the App starts is a launchd job running the client, as is `slashfs agent install`.
  Each Drive has one job, and its "Mount at login" switch is only where the job file sits:
  `~/Library/LaunchAgents` when it is on, so launchd mounts the Drive at every login, and
  `~/Library/Application Support/slashfs/jobs` when it is off, so the job runs only when the
  user mounts the Drive. Turning the switch on or off moves the file and neither mounts nor
  unmounts the Drive. Ejecting or unmounting never changes the switch. With the switch off, the
  user can still mount the Drive from the App or the CLI.
- `slashfs agent install <drive>` turns the switch on. The job mounts the Drive at
  `~/slashfs/<Drive name>` with the Master Key from the Keychain, and names the Drive by its ID
  only. `slashfs agent uninstall` unloads and deletes every slashfs job, in either folder.
- A job names the real path of the binary inside the App bundle, never a `PATH` symlink.
- launchd starts the client again if it fails, crashes or is killed, but not after a clean
  unmount (`slashfs unmount`, or Eject in Finder): that Drive stays unmounted until the next
  login. A killed client leaves a `hard` mount on a dead server; the restart force-unmounts it
  first. The agent keeps its Writer Lease holder ID in the Keychain, so a restart gets back the
  lease it held and mounts read-write
  ([ADR-0012](docs/adr/0012-launchd-agent-keeps-its-lease-holder-across-restarts.md)).
- At logout and shutdown launchd sends SIGTERM and kills the client 60 s later (`ExitTimeOut`;
  macOS may allow less at shutdown). The client unmounts, even with files open, and has 45 s
  to Commit what is Pending. While it Commits, a record of the Pending byte count sits in
  `~/Library/Application Support/slashfs/agent`. If the Commit fails, runs out of time or is
  killed, the next start finds the record and tells the user, in a notification, how much was
  lost on which Drive. `slashfs agent uninstall` reports such a loss too.
- The job writes no log file, since messages name Drives. What the user must see goes to a
  notification.

## 6. Defaults

| Setting | Default |
| :-- | :-- |
| FastCDC sizes | min 256 KiB, average 1 MiB, max 4 MiB |
| Pack size cap | 64 MiB, 0G padding-aligned |
| Commit trigger | Pending idle for 2 s, or 64 MiB Pending |
| Pending buffer cap | RAM/8, clamped to 256 MiB–1 GiB |
| Read cache | RAM/8, clamped to 256 MiB–2 GiB |
| Read-ahead | 4 Chunks when reads are sequential |
| Chunk fetch timeout | 4 s, then `EIO` |
| Writer Lease | renewed every 30 s, expires after 2 min |
| Quitting at logout or shutdown | 45 s to Commit, killed by launchd after 60 s |
| Quota | 100 GiB uploaded per user |
| Mount options | `locallocks`, `rsize=1048576`, `wsize=262144`, `hard` |
| NFS FSINFO | advertises a 1 MiB preferred read size (`nfsserve` defaults to 124 KiB) |

## 7. 0G facts this design relies on

Checked against 0G source and mainnet in November 2026:

- **Segments:** 256 KiB, built from 256-byte sectors. Submissions pad to a multiple of
  nextPow2/16 sectors, which adds up to 12.5%.
- **Batching:** `Flow.batchSubmit` puts several files in one transaction at about 95k gas per
  extra file (block gas limit 36M). Each `Submission` carries `length`, `tags`, `nodes` and
  `submitter`; `nodes` can only be computed from the file's bytes.
- **Merkle tree:** keccak over 256-byte sectors, with 0G's own padding rules. Storage nodes
  accept a segment only if its proof matches the root the Flow contract recorded, so our tree
  must match 0G's exactly (checked by golden vectors, ADR-0007).
- **Segment upload:** `zgs_uploadSegments` is plain, unsigned JSON-RPC. Only the Flow
  transaction needs a key, and the Relayer sends it.
- **Storage fee:** about 0.129 0G per GiB.
- **Gas:** about 0.002 0G per submission, at ~4 gwei.
- **Block time:** about 0.84 s.
- **Uploads larger than 10 MB:** the client must wait for the transaction receipt and for
  storage nodes to see the log entry. The SDKs poll for this at 1 s intervals.
- **Reads:** storage-node RPC serves any range within one file, up to 256 KiB per call.
  Segments are sharded across nodes, and the indexer reports which nodes hold which shards.
- **Retention:** storage is priced per year. Whether data expires is not confirmed; this is a
  Phase 0 item.

## 8. Honesty notes

- **"Zero bytes on disk"** covers slashfs's own storage of Drive data. Pending data and the read
  cache are not locked in RAM, so macOS can swap them out. Apple Silicon always encrypts swap,
  with a key that is lost at reboot. Apps can still write their own temp files elsewhere.
  Every file on a Drive reports 0 bytes used, so Finder shows "Zero bytes on disk". `du`
  and `stat` still count blocks for the full file size: the macOS NFSv3 client passes the
  server's figure only to the allocation size Finder reads, and the kernel derives
  `st_blocks` from the file size. So tools that guess at sparse files from `st_blocks`
  (`tar --sparse`, `rsync -S`) still see a normal file.
- **"Saved"** means encrypted in RAM. A crash or power loss before the next Commit loses that
  data, up to the Pending buffer cap. `slashfs status` shows how much is at risk.
  Logging out or shutting down gives the launchd agent at most 45 s to Commit; what it can't
  Commit in that time is lost, and the next login says so.
- **"Open without downloading first"** is bounded by the user's connection and by 0G storage
  node latency. Phase 0 sets the bar.
- **"Private"** holds for content and names. 0G observers can still see Pack sizes, timing, and
  that uploads share a Drive ID tag. All Packs come from one sponsor wallet.
- **"Works with the apps you already use"** comes with one macOS prompt per app. macOS treats
  the Drive as a network volume, so the first time an app other than Finder touches it, macOS
  asks whether that app may access files on a network volume, and the app's file calls wait for
  the answer. Onboarding explains this. A process with no app to show the dialog (launchd jobs,
  cron, SSH sessions) can fail with `EPERM`; `slashfs status` should name the permission when it
  sees `stat` succeed and `open` fail. See ADR-0001.

## 9. Phase 0 spikes and go/no-go targets

Measured on Galileo and on mainnet, over a 100 Mbps link:

| Spike | Target |
| :-- | :-- |
| Cold random read, time to first byte | p50 ≤ 500 ms, p95 ≤ 1.5 s |
| Sequential read throughput | ≥ 30 MB/s |
| Commit, start to Head moved | ≤ 10 s |
| Loopback NFS mount | Mounts on macOS 14, 15, 26 with no password, no System Settings visit, no root, no kext; apps other than Finder ask once for network-volume access |
| Retention | Actual 0G expiry or renewal rule confirmed |

If the read targets are missed, the "open without downloading first" promise has to be
rethought, not tuned.

## 10. Assumptions

These were not decided explicitly; change them here if they are wrong.

- Default mount point is `~/slashfs/<Drive name>`, because `/Volumes` needs root.
- The alpha ships as a signed, notarized App (with the CLI inside it) as a DMG and through a
  Homebrew cask, using an Apple Developer ID. Updates come through `brew upgrade`; Sparkle
  comes after the alpha.
- Drive names are only stored sealed with the wrapped Drive Key, and file names only inside
  encrypted Manifest nodes.
- Logs never contain file names or content.

## 11. After the MVP

Live sync across mounted Macs through the Durable Object, a version browser, Drive fork, garbage
collection with Pack compaction, storage renewal, a durable-save mode (UNSTABLE writes plus
COMMIT), an FSKit mount, Sparkle updates, Linux (libfuse) and Windows (WinFSP or ProjectedFS)
Apps over the same CLI, billing, team Drives.
