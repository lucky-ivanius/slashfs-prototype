# Technical Specification: slashfs MVP

> Status: v4 (alpha). Supersedes v3. Decisions are recorded in [`docs/adr/`](docs/adr/) and
> terms are defined in [`GLOSSARY.md`](GLOSSARY.md); this document uses the glossary's terms.
>
> v4 adds Workspaces, Agents, writing together and Live Sync, and drops the Recovery Phrase
> from onboarding ([#75](https://github.com/0verlabs/slashfs/issues/75), ADR-0014 to ADR-0019).
> Until #75 lands, parts of v4 are still being built: several writers replaced the Writer
> Lease (ADR-0011) in #79, Live Sync arrived in #80, onboarding without a phrase and the
> Recovery Key in #82, Agents in #84, and the Linux CLI with its FUSE mount in #85.
> Removing an Agent starts a new Drive Key Generation since #86, shared Workspaces
> arrived in #87, and removing a Member in Clerk in #88. The Coordinator was called the
> Relayer (`relayer/`) until #76 renamed it.

---

## 1. Product and MVP scope

slashfs is a zero-disk virtual drive for people and the AI agents they run. A Drive mounts on a
Mac, or in an Agent's Linux sandbox, like a normal disk, while its encrypted content lives on 0G
Storage and is only ever held locally in RAM. Every Drive belongs to a Workspace, and everyone in
it works in the same Drives at the same time.

The alpha proves these promises:

- **Zero bytes on disk.** Drive content and metadata are never written to local disk by slashfs.
- **Open without downloading first.** Reads fetch only the Chunks that cover the requested range.
- **Private by default.** Everything leaving a device is encrypted with keys only the Workspace's
  Members and Agents hold. Neither slashfs nor 0G can read it.
- **Verifiable.** Every Pack's Merkle root is recorded on chain by 0G's Flow contract, and storage
  nodes must prove what they serve against it.
- **Shared and live.** Everyone with write access can write at once. Changes to different files
  merge, and every mount sees each new Commit within seconds (Live Sync).

**Audience:** small software teams who run several coding agents, on their laptops and in cloud
sandboxes, against the same files. The alpha is a closed group of about 5–20 invited users, with
personal Workspaces and Agents only: Clerk's Organization creation is off, so shared Workspaces
are built but not yet open. Sign-in is invite-only, and there is no billing and no quota.

**How users get it:** people use the macOS app, a menu bar app that runs the Client (§5.8).
Agents use the `slashfs` CLI on Linux, which mounts a Drive with FUSE and signs in with an Agent
token (§4.1). The CLI on macOS is an internal development tool and is not published
([ADR-0013](docs/adr/0013-macos-app-runs-the-client-in-process.md)).

**Out of scope for the alpha:** 0G Storage V2, telling a writer their change was replaced,
restoring it, a version browser, Drive fork, garbage collection, storage renewal, folder or
file sharing, read-only Members, people on Linux, Windows, MCP, billing and quota.

## 2. Decisions

| Area | Decision | Record |
| :-- | :-- | :-- |
| macOS mount | Loopback NFSv3 server written in Rust, mounted with `mount_nfs` | [ADR-0001](docs/adr/0001-loopback-nfs-mount-on-macos.md) |
| Linux mount | FUSE 3 through `fuser`, which links no libfuse; one static binary per architecture | [ADR-0023](docs/adr/0023-linux-mounts-with-fuse-through-fuser-without-libfuse.md) |
| Encryption | XChaCha20-Poly1305 per Chunk; keyed BLAKE3 Chunk IDs; dedup within a Drive only | [ADR-0002](docs/adr/0002-chunk-encryption-and-dedup.md) |
| Namespace | Encrypted Manifests on 0G's log layer; Head in a Cloudflare Durable Object; no 0G KV | [ADR-0003](docs/adr/0003-manifest-files-and-durable-object-head.md) |
| Uploads | Chunks and Manifest nodes travel in Packs, one 0G transaction per Commit | [ADR-0004](docs/adr/0004-chunks-uploaded-in-packs.md) |
| Durability | Saved means encrypted in RAM; Commit follows within seconds | [ADR-0005](docs/adr/0005-saved-means-encrypted-in-ram.md) |
| Manifest references | References into the same Commit count Packs back from the referring node | [ADR-0006](docs/adr/0006-pack-relative-manifest-references.md) |
| 0G client | Own minimal client in `crates/zg`, no SDK or `ethers` | [ADR-0007](docs/adr/0007-own-minimal-0g-client.md) |
| Drive names | Sealed with the wrapped Drive Key; ownership in the Drive's Durable Object | [ADR-0009](docs/adr/0009-drive-names-sealed-with-the-wrapped-drive-key.md) |
| Gas | The Coordinator pays for every 0G transaction from one sponsor wallet | §4.2 |
| Identity | Clerk, invite-only; Workspaces are Clerk Organizations | §4.2, [ADR-0016](docs/adr/0016-workspaces-are-clerk-organizations-with-keys-in-the-coordinator.md) |
| Service name | The Relayer is renamed the Coordinator and keeps all its jobs | [ADR-0015](docs/adr/0015-relayer-renamed-coordinator.md) |
| Concurrency | Every Member and read-write Agent Commits at once; per-path merge, last Commit wins on a path both changed | [ADR-0014](docs/adr/0014-several-writers-replace-the-writer-lease.md) |
| Sharing keys | Workspace Key sealed to each Member with HPKE; Drive Keys wrapped under it | [ADR-0016](docs/adr/0016-workspaces-are-clerk-organizations-with-keys-in-the-coordinator.md) |
| Removal | A new Drive Key Generation, no re-encryption | [ADR-0017](docs/adr/0017-new-drive-key-generation-on-removal-without-re-encryption.md) |
| Agents | A token holding a Clerk API key and the Agent's private key | [ADR-0018](docs/adr/0018-agent-tokens-carry-a-clerk-api-key-and-the-agent-private-key.md) |
| Master Key | Synced by iCloud Keychain; shown as a Recovery Key in Settings | [ADR-0019](docs/adr/0019-master-key-synced-by-icloud-keychain-and-recovery-key-shown-in-the-app.md) |
| Mount folders | `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive ID>`; the personal Drive keeps a name two Drives share | [ADR-0021](docs/adr/0021-drives-mount-under-account-workspace-and-drive-id.md) |
| Client | A SwiftUI menu bar app running the Rust Client in-process through UniFFI; a Linux CLI for Agents; the macOS CLI is internal | [ADR-0013](docs/adr/0013-macos-app-runs-the-client-in-process.md) |
| Networks | Development on Galileo testnet; alpha on 0G mainnet | — |

## 3. Architecture

```
+------------------------------- Mac (Apple Silicon, macOS 14+) -------------------------------+
|  Finder / apps / agents                                                                       |
|        | POSIX file calls                                                                     |
|  macOS kernel NFS client --- localhost NFSv3 ---> slashfs app (SwiftUI + Rust Client)         |
|                                                     - NFS server (nfsserve)                   |
|                                                     - Manifest tree (RAM)                     |
|                                                     - read cache, read-ahead (RAM)            |
|                                                     - Pending buffer (RAM, encrypted)         |
|                                                     - FastCDC, XChaCha20-Poly1305, Packs      |
|  macOS Keychain: Master Key                         |                     |                   |
+-----------------------------------------------------|---------------------|-------------------+
                       Pack segments up / down      |                     | HTTPS (Clerk JWT)
                       (storage node RPC)           v                     v
+------------------- 0G Storage ----------------------+   +----- Cloudflare: Coordinator -----------+
|  storage nodes: Packs (ciphertext) in 256 KiB        |   |  Worker (TypeScript, Vite+)             |
|  segments; indexer: node discovery                   |   |  Durable Object per Drive: Head,        |
|  Flow contract: one submission per Commit  <---------+---|    wrapped keys, Live Sync pushes       |
+------------------------------------------------------+   |  Durable Object: sponsor wallet nonces |
                                                           |  bytes counted per account             |
                                                           +----------------------------------------+
```

A Linux sandbox runs the same Client in the `slashfs` CLI, with a FUSE mount in place of NFS
and the Agent token, held in RAM, in place of the Keychain. Clerk holds accounts and Workspace
membership, and the Coordinator asks it (§4.2).

## 4. Components

### 4.1 Client (Rust, with a Swift app)

One Cargo workspace:

- `crates/core`: Chunking, encryption, Packs, the Manifest tree, the read cache, the Pending
  buffer, the Commit pipeline and its merge after a lost compare-and-swap, the 0G storage
  adapter and the Coordinator client. It has no knowledge of NFS or FUSE.
- `crates/zg` (package `slashfs-zg`, arrives after #7): the 0G client. It computes the 0G
  Merkle tree (Pack root, submission `nodes`, segment proofs) and the shard config, and talks
  async JSON-RPC to storage nodes and the indexer. It knows only 0G concepts, nothing about
  Packs, Drives or the Coordinator.
- `crates/nfs`: the loopback NFS server for macOS, built on `nfsserve`. `slashfs-client`'s
  macOS `MountAdapter` serves and mounts Drives through it.
- `crates/fuse` (package `slashfs-fuse`): the FUSE 3 file system for Linux, built on `fuser`,
  which links no libfuse: root mounts with mount(2), any other user through `fusermount3`.
  `slashfs-client`'s Linux `MountAdapter` serves and mounts Drives through it. A file removed
  or replaced while open stays readable until it closes, under a hidden name in the Drive's
  root. Both adapters list a folder the same way, without the AppleDouble files a Mac keeps
  beside its files (ADR-0010).
- `crates/client` (package `slashfs-client`): everything a Client does beyond the engine.
  That is sign-in (Clerk for people, an Agent token for Agents), the secret store, onboarding
  and the Recovery Key, Workspaces and their Drives, Agents, making a new Drive Key Generation
  when the Coordinator asks, mount and unmount, the Live Sync connection, waiting for Pending
  on unmount, status, and the lost-Pending record. Every platform-specific
  piece sits behind a trait: secret storage, the mount adapter, mounting at login, and
  memory-pressure signals. The macOS adapter is loopback NFS and the Linux adapter is FUSE. A
  secret store only keeps bytes under a kind (session, Master Key, device ID) and an account
  name; `slashfs-client` names the accounts and encodes the secrets, so every platform keeps
  them the same way. On Linux the Agent token comes from `SLASHFS_AGENT_TOKEN` and stays in RAM.
  Mounts report a structured status per Drive (writable, read-only because the Agent is
  read-only, removed from the Workspace, or not mounted; bytes not yet uploaded; the last
  Commit) and events, with no wording for a UI. The crate has no
  terminal output and no `clap`, and `slashfs_client::testing` has in-memory fakes of the
  Coordinator, the secret and record stores, the mount adapter and memory pressure for front
  ends' tests.
- `crates/ffi` (package `slashfs-ffi`): `slashfs-client` exposed to Swift through UniFFI,
  built as an Apple Silicon XCFramework. Its API has async calls, status callbacks and errors
  a UI can show, and no macOS types.
- `crates/cli`: the `slashfs` binary, a thin front end over `slashfs-client`. On Linux it is
  published for Agents (x86_64 and arm64), signs in only with `SLASHFS_AGENT_TOKEN`, and offers
  `mount`, `status` and `unmount`. On macOS it is internal (`login`, `init`, `recover`,
  `recovery-key`, `mount`, `unmount`, `status`, and the development commands `seed` and
  `cat`) and not published.
  Commands name a Drive; the Head and the wrapped keys come from the Coordinator. When two
  of the account's Drives have the name, the one in the personal Workspace has it, and
  `--workspace` names another Workspace by its ID or name (ADR-0021).

Outside the workspace, `apps/macos/` holds the macOS app (§5.8): an XcodeGen `project.yml`
(the `.xcodeproj` is generated and not committed), a local Swift package `SlashfsKit` that
wraps the generated bindings and the XCFramework and holds the menu model, and a script that
builds the Rust side for `aarch64-apple-darwin` and regenerates the bindings. Later platforms get their own
`apps/<platform>/` over the same `slashfs-ffi`.

The 0G storage adapter reads and commits only through `crates/zg`, which replaced the official
Rust SDK and `ethers` ([ADR-0007](docs/adr/0007-own-minimal-0g-client.md)). The client signs
nothing, holds no wallet or private key, and needs no EVM RPC endpoint. The SDK is still used
outside the workspace, by `tools/zg-golden`, to write `crates/zg`'s golden-vector fixtures.

### 4.2 Coordinator (TypeScript on Cloudflare)

A Vite+ project (`vp`) using `@cloudflare/vite-plugin` and Wrangler, under `coordinator/`,
deployed as `slashfs-coordinator-dev` and `slashfs-coordinator`
([ADR-0015](docs/adr/0015-relayer-renamed-coordinator.md)). It never sees plaintext or
unwrapped keys. It provides:

- **Sign-in check:** verifies the Clerk access token on every call; only invited accounts
  pass. The Client signs in through Clerk's OAuth (authorization code with PKCE, the system
  browser and a loopback redirect) and keeps the session in the macOS Keychain. The Coordinator verifies the
  access token with Clerk's SDK (`@clerk/hono`): its signature against the instance's keys,
  its type and its expiry. It then checks the token was issued to the slashfs OAuth
  application, because every OAuth application on the instance gets tokens signed with the
  same keys. Clerk's restricted sign-up mode keeps the invite list: only invited people can
  create an account, so every valid token belongs to one. An Agent presents the Clerk API key
  from its token instead, and the Coordinator accepts only API keys carrying its Agent claim,
  because users can make their own API keys through Clerk's Frontend API (ADR-0018).
- **Membership:** a personal Workspace is a Clerk personal account and a shared Workspace a
  Clerk Organization, whose `org:admin` members are its Admins (ADR-0016). The Coordinator
  checks membership on every request from its own cache. On a miss it asks Clerk's Backend API
  and keeps the answer for 5 minutes, and Clerk's `organizationMembership.deleted` webhook
  drops an entry at once. It never takes membership from a sign-in token: OAuth access tokens
  last a day and name at most one Organization.
- **Usage:** counts uploaded Pack bytes per account, by the sectors in each Pack's `nodes`,
  which is what the Flow contract charges for, and never trusts the `length` the client sends.
  It refuses nothing for size.
- **Pack submission:** one call per Commit.
  - *Request:* the Drive ID, plus a list of Packs, each with its `length` and `nodes` (the
    subtree roots and heights of the 0G Merkle tree). The client computes `nodes`, because the
    Coordinator never sees Pack bytes, and a root and size alone can't be submitted.
  - *Coordinator's job:* check sign-in and that the caller may write to the Drive, then build
    each Flow `Submission`. It sets `tags` to the Drive ID and `submitter` to the sponsor
    wallet, so the client sets neither. It sends all of the Commit's Packs in one `batchSubmit`
    from the sponsor wallet. A single Durable Object assigns wallet nonces one at a time,
    because concurrent transactions from one wallet otherwise collide.
  - *Response:* the transaction hash, plus each Pack's sequence number, read from the
    transaction's `Submit` events.
  - *Who may write:* a Member of the Drive's Workspace, or a read-write Agent of the Drive. The
    Coordinator refuses anyone else before it sends anything, so only they spend the sponsor
    wallet and carry a Drive's tag.
- **Workspace state** (one Durable Object per Workspace): its Drives, the current Drive Key
  Generation and whether it needs a new one, and the Workspace Key wrapped under the owner's
  Master Key (personal) or sealed to each Member's public key (shared).
- **Account keys:** each account's X25519 public key, and the random device IDs of the Macs
  that have opened its Drives.
- **Drive state** (one Durable Object per Drive): the Head, each Drive Key Generation wrapped
  under the Workspace Key, each Agent's sealed Drive Key and access, and the Live Sync
  WebSocket. A Drive the caller can't reach answers like one that doesn't exist. A Workspace
  holds at most 100 Drives (ADR-0009).
  - `POST /v1/drives` creates a Drive in a Workspace from its ID and wrapped key, with no Head.
    A retry with the same body changes nothing; an ID in use is refused.
  - `GET /v1/drives` lists the Drives the caller can reach, each with its wrapped keys and
    Head. `GET /v1/drives/:driveId` reads one. A Drive also has `previousKeys`, each earlier
    Drive Key encrypted under the one after it, and `needsGeneration`. While that is true, a
    Member sees `agents`, the ID and public key of each Agent the next generation is to be
    sealed to.
  - `PUT /v1/drives/:driveId/head` moves the Head by compare-and-swap. The body names the Head
    the Commit started from (`null` before the first Commit), the new Head and the Drive Key
    Generation it was sealed with. If the Head has moved on, it refuses with `head_moved` and
    the current Head. If the generation is not the Drive's, it refuses with
    `old_generation`. Either way it changes nothing. A body with no generation, from a Client
    made before generations, counts as generation 1. Each move is pushed to every mount
    connected to the Drive's Live Sync WebSocket.
  - `POST /v1/drives/:driveId/generations` stores a Drive's next Drive Key Generation, for a
    Member: the generation, the new Drive Key wrapped under the Workspace Key, the current
    Drive Key encrypted under the new one (`previousKey`), and the new key sealed to each of
    the Drive's Agents. It is stored only if the Drive needs a new generation and is still at
    the one before; otherwise it answers `old_generation`. It must be sealed to exactly the
    Drive's Agents, or it answers `agents_changed`. Either way it changes nothing.
  - `GET /v1/drives/:driveId/live` opens the Live Sync WebSocket. It sends
    `{ "type": "current", "head": … }` first and in answer to `{ "type": "ask" }`, and
    `{ "type": "head", "head": … }` on every move, in the order the Head moved. After the
    first `current`, and whenever either changes, it sends
    `{ "type": "generation", "generation": …, "needsGeneration": … }`. A Member removed from
    the Workspace hears `{ "type": "removed" }`, and an Agent's or a Member's socket is then
    closed with code 4001.
  - `PUT /v1/account/key` stores the caller's X25519 public key, sent the first time a Mac
    sets the account up. The same key again changes nothing; another one is refused with
    `account_key_exists`, which tells a second Mac setting up the account at the same time
    to recover instead. `GET /v1/account` reads it back, with `devices`, how many Macs have
    opened the account's Drives, and `recoveryKeyCopied`.
  - `PUT /v1/account/devices/:deviceId` records that the Mac with that random device ID (16
    bytes of hex) opened one of the account's Drives; the app sends it at its first mount.
    `PUT /v1/account/recovery-key-copied` records that the user copied their Recovery Key.
    Both change nothing when sent again, and answer like `GET /v1/account`. An account
    keeps at most 100 device IDs.
  - `GET /v1/workspaces` lists the caller's Workspaces that are set up, each with its Drive
    Key Generation and wrapped Workspace Key. `PUT /v1/workspaces/personal` sets up the
    caller's personal Workspace, whose ID is their Clerk user ID, at generation 1. A retry
    with the same key changes nothing; another key is refused with `workspace_exists`.
  - `POST /v1/drives` names the Workspace and the Drive Key Generation the key was wrapped
    for. A Workspace the caller isn't a Member of, or that isn't set up, answers
    `workspace_not_found`; another generation than the Workspace's answers `old_generation`.
  - `GET /v1/workspaces/:workspaceId/agents` lists a Workspace's Agents for its Admin, each
    with its name, public key, Drives and their access, and `createdAt` and
    `lastConnectedAt` in milliseconds (to the minute). `POST` makes one from a name, the
    Agent's X25519 public key and, for each chosen Drive, its access (`read_write` or
    `read_only`), Drive Key Generation and HPKE-sealed Drive Key. The Coordinator checks
    every Drive first, then makes a Clerk API key whose subject is the Workspace (the account
    for a personal one) and whose claims name the Agent and the Workspace, and answers with
    the Agent and the key, once. `DELETE …/agents/:agentId` revokes the key, forgets its
    cache entry, takes away its grants, closes its Live Sync sockets and marks each of its
    Drives as needing a new Drive Key Generation (§5.6). A failure in Clerk changes nothing.
  - An Agent calls with its API key (`ak_…`) as the bearer token. The Coordinator accepts it
    only if Clerk verifies it, it carries the Agent claim for the Workspace that is its
    subject, it is the key made for the Agent the claim names, and that Agent is still in its
    Workspace. Clerk's answer is kept for 5 minutes in a Durable Object named by the key's
    SHA-256. An Agent reaches only `GET /v1/drives`, which lists its Drives with their sealed
    keys and access, `GET /v1/drives/:driveId`, `PUT …/head` and `…/live` for those Drives,
    and `POST /v1/commits`. A read-only Agent's Head moves and Commits are refused with
    `read_only`, and every other route answers `not_for_agents`. Its uploads count against
    the account that owns its Workspace.
  - `GET /v1/workspaces` gives each Workspace's `name` (null for the personal one) and
    whether the caller is its `admin`, and `canCreateWorkspaces`, whether Clerk lets the caller
    make Organizations. A shared Workspace carries `sealedKey`, the Workspace Key sealed to the
    caller, or null until an Admin seals it to them; its Drives wait until then.
  - `POST /v1/workspaces` makes a shared Workspace from a name: a Clerk Organization whose
    first Admin is the caller. It is refused with `workspaces_off` while Clerk's "Allow
    user-created organizations" is off for the caller. `PUT /v1/workspaces/:workspaceId`
    then sets it up at generation 1, for an Admin, with the Workspace Key sealed to their own
    public key, which needs the Organization's ID first. A retry with the same key changes
    nothing; another key is refused with `workspace_exists`.
  - Members join by Invitation, never without consent
    ([ADR-0022](docs/adr/0022-members-join-by-accepting-a-clerk-organization-invitation.md)).
    Clerk keeps the Invitations as its Organization invitations, and emails each one. An
    Admin invites an email address with `POST /v1/workspaces/:workspaceId/invitations`, which
    answers 204 whether or not an account has it, whether or not that account is set up, and
    whether it was invited already or is a Member already. As Clerk's defaults allow, a
    person with no account who opens the emailed link signs up, past the invite list, and
    joins. The Admin's user ID and name
    (their email when Clerk has no name) go in the invitation's private metadata.
  - `GET /v1/invitations` lists the pending Invitations Clerk matched to the caller's email
    addresses, the newest per Workspace, leaving out Workspaces they belong to already:
    each one's `workspaceId`, `name`, `invitedBy` (null for one sent from Clerk's dashboard)
    and `invitedAt`. Nothing else of the Workspace shows.
    Each also has `acceptUrl`, the link Clerk's hosted pages accept it at, as in Clerk's
    email. Accepting is Clerk's own workflow: the person opens the link and Clerk makes them
    an `org:member`. The Coordinator never makes a Member itself.
    `DELETE /v1/invitations/:workspaceId` declines it, which revokes it.
  - Clerk's `organizationMembership.created` webhook, taken like the `deleted` one, drops the
    new Member's cache entry, so they reach the Workspace at once, and records them as
    waiting for its key.
  - A Member that Clerk counts but who has no Workspace Key at the Workspace's generation,
    because they accepted or were added in Clerk's dashboard, is recorded as waiting once
    they accept or list their Workspaces. For an Admin, `GET /v1/workspaces` lists those
    Clerk still counts as `newMembers`, each with its `userId` and `publicKey`, and an empty
    list while the Workspace needs a new generation. The first Admin's app to see them seals
    the Workspace Key to each and sends it with `PUT …/members/:userId/key`. It is kept only
    at the Workspace's generation and while it needs no new one (`old_generation`
    otherwise), only for an account Clerk
    counts as a Member (`member_not_found` otherwise), and only if no Admin sealed it first.
  - A Member who isn't an Admin is refused with `not_admin` where only Admins may act:
    setting a Workspace up, inviting Members, sealing the Workspace Key to them, and listing,
    making or removing Agents. Anyone
    who isn't a Member gets `workspace_not_found`, and the Workspace's Drives answer like
    Drives that don't exist.
  - Membership comes from Clerk's Backend API, one call for the account's Organization
    memberships and one for its user, kept for 5 minutes in a Durable Object per account.
    Dropping an entry counts a version up, so an answer Clerk gave before the change is
    never kept after it. A call about one Drive of the caller's personal Workspace (reading
    it, moving its Head, Live Sync, Commits, creating it) needs no word from Clerk, so a
    mount of a personal Drive keeps working while Clerk is down; listing Drives still asks.
  - `POST /v1/webhooks/clerk` takes Clerk's webhooks, which need no sign-in. Each is checked
    against the endpoint's signing secret (`CLERK_WEBHOOK_SIGNING_SECRET`, Standard Webhooks
    through Svix). One that doesn't check, or was sent more than 5 minutes either side of
    now, is refused with `bad_webhook`. The Workspace remembers each message ID it took for
    10 minutes, and one sent again is refused with `webhook_replayed`. Either way nothing
    changes. Only `organizationMembership.deleted` does anything (§5.6): it drops the
    Member's cache entry and their sealed Workspace Key, sends `{ "type": "removed" }` to
    their Live Sync sockets on the Workspace's Drives and closes them with code 4001, and,
    if a Workspace Key had been sealed to them, marks the Workspace and each of its Drives
    as needing a new generation. A failure part-way forgets the message ID, so Clerk's
    retry finishes it.
  - While a shared Workspace needs a new generation, `GET /v1/workspaces` lists its
    `members`, the `userId` and `publicKey` of each Member it keeps a sealed key for. Every
    Workspace also has `previousKeys`, each earlier Workspace Key encrypted under the one
    after it, and `needsGeneration`. `POST /v1/workspaces/:workspaceId/generations` stores the
    next one, for any of its Members: the generation, the current Workspace Key encrypted
    under the new one (`previousKey`), and the new one sealed to each Member. It is stored
    only if the Workspace needs it and is still at the generation before (`old_generation`
    otherwise), and only if it is sealed to exactly those Members (`members_changed`
    otherwise).
  - Each Drive records `workspaceGeneration`, the generation of the Workspace Key its newest
    Drive Key is wrapped under. `POST /v1/drives` names the Workspace Key's generation, and
    the Drive starts at the first Drive Key Generation. A Drive's next generation names its
    `workspaceGeneration` too (1 if it names none), and is refused with `old_generation`
    unless that is the Workspace's newest and the Workspace needs no new one. A Drive made
    while the Workspace waits for its new Workspace Key needs a new generation too.

## 5. Data model and flows

### 5.1 Keys

- The **Master Key** is 256 random bits created at a person's first sign-in. It is stored in
  the Keychain as a synchronizable item, so iCloud Keychain carries it to every Mac on the
  same Apple Account. Debug builds signed ad hoc keep it in the login keychain, which doesn't
  sync ([ADR-0019](docs/adr/0019-master-key-synced-by-icloud-keychain-and-recovery-key-shown-in-the-app.md)).
- Each account has an **X25519 key pair**, derived from the Master Key with HKDF. Its public
  half goes to the Coordinator at first sign-in.
- Each Workspace has a **Workspace Key**, 256 random bits. A personal Workspace's is wrapped
  under the Master Key with XChaCha20-Poly1305. A shared Workspace's is sealed to each
  Member's public key with HPKE (RFC 9180: DHKEM X25519, HKDF-SHA256, ChaCha20-Poly1305), with
  the Workspace ID and Drive Key Generation in the HPKE `info`
  ([ADR-0016](docs/adr/0016-workspaces-are-clerk-organizations-with-keys-in-the-coordinator.md)).
- Each **Drive Key** is 256 random bits, wrapped under its Workspace Key with
  XChaCha20-Poly1305 and stored in the Drive's Durable Object. The wrapped key also seals the
  Drive's name, and is bound to the Drive ID, so it only unwraps for its own Drive (ADR-0009).
  It is also sealed with HPKE to each Agent that uses the Drive (ADR-0018), with the Drive
  ID and its Drive Key Generation in the HPKE `info`, and the Drive's name with it.
- **Drive Key Generations.** Removing a Member or an Agent starts a new generation. Each new
  Drive Key holds the previous one, encrypted under it, so the newest opens all older ones
  ([ADR-0017](docs/adr/0017-new-drive-key-generation-on-removal-without-re-encryption.md)).
- Keys for Chunk encryption and Manifest encryption are derived from the Drive Key Generation
  that sealed them, with HKDF, one key per purpose. The Chunk ID key is derived from the
  Drive's first generation and never changes, so deduplication works across generations.
- Unwrapped keys exist only in the RAM of a device using the Drive. The Keychain holds the
  session, the Master Key and the device ID, never a Workspace Key or Drive Key.
- **The Recovery Key** is the Master Key written out, as 24 BIP39 words and as a code with a
  checksum. Both stand for the same 256 bits (§5.8). The code is the Master Key followed by
  the first 3 bytes of its SHA-256, as 56 Crockford base32 characters in groups of 4, such
  as `000G-40R4-…-63ED`; reading it ignores case, dashes and spaces. A wrong word, a wrong
  character or a bad checksum is refused before the Coordinator is asked anything.
- **The CLI on macOS** (`slashfs init` and `slashfs recover`) does the same as onboarding,
  and `slashfs recovery-key` shows the Recovery Key.

### 5.2 Chunks and Packs

- File content is cut with FastCDC: minimum 256 KiB, average 1 MiB, maximum 4 MiB.
- **Chunk ID** = BLAKE3 of the plaintext, keyed with the Drive's Chunk ID key. If a Chunk ID is
  already in the Drive, the Chunk is not uploaded again.
- Each Chunk is encrypted with XChaCha20-Poly1305 and a random 24-byte nonce.
- A **Pack** is one 0G file holding the encrypted Chunks and Manifest nodes of one Commit. It is
  sized to a 0G padding boundary (power of two, or a multiple of nextPow2/16) and capped at
  64 MiB by default. A Commit that needs more than one Pack submits them in one `batchSubmit`.
- Every Pack upload carries a 0G tag containing the random Drive ID, so the Head can be rebuilt
  from the chain later. A rebuild accepts only a Manifest sealed with the Drive's newest Drive
  Key Generation, so a removed Member can't plant one sealed with an old key (ADR-0017).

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

1. On mount, the client fetches the Head from the Coordinator, then the Manifest nodes it needs,
   lazily, by folder. Listing a folder never fetches file content. It then follows the Head
   through Live Sync (§5.6).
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
   pass the cap by that much. If the mount is quitting, or its Agent is read-only or removed,
   no Commit can make room, and the waiting write fails with `EIO` instead of hanging. On memory-pressure WARN the cap and the read cache halve; on
   CRITICAL they drop to their floors (256 MiB each). Bytes already Pending stay when the cap
   drops. Only later writes wait, until Commits bring the buffer under the new cap. The mount
   reads the macOS level (`kern.memorystatus_vm_pressure_level`) once a second. Linux has no
   such level, so there the mount reads how much memory is left, under the cgroup v2 limit if
   there is one or else `MemAvailable`: under 15 % is WARN and under 5 % CRITICAL. RAM is the
   cgroup's limit where that is lower than the machine's.
3. **A Commit starts** when Pending data has been idle for 2 s, or when it reaches 64 MiB. At
   most one Commit per Drive is in flight; new writes collect for the next one.
4. **The Commit pipeline:**
   1. Build the Pack: new Chunks plus the rewritten Manifest nodes.
   2. Compute its 0G Merkle tree locally: the root, the submission `nodes`, and the segment
      proofs.
   3. Send each Pack's `length` and `nodes` to the Coordinator, which submits the Commit and
      returns each Pack's sequence number (§4.2).
   4. Upload the segments with their proofs to storage nodes once they have the transaction.
      This is unsigned storage-node RPC and needs no wallet.
   5. Wait until the Pack is finalized.
   6. Move the Head with compare-and-swap against the Head the Commit started from. If another
      Commit moved it first, merge and Commit again (§5.6).
5. Rename, delete, truncate and mkdir change only Manifest nodes, and are Committed the same way.
6. macOS metadata files (`._*` AppleDouble files and `.DS_Store`) are stored like any other file,
   so Finder tags and other extended attributes survive a remount. A folder listing leaves out
   each `._<name>` file whose `<name>` is in the same folder, as a local disk shows no such
   files. macOS still opens them by name. An orphaned `._` file stays listed, so the kernel can
   remove it before it removes the folder (ADR-0010). Deleted content stays on 0G: the MVP has
   no garbage collection.
7. The app's menu shows Pending bytes and the last Commit for each Drive (§5.8), as does
   `slashfs status`. Unmount and quit wait until nothing is Pending.
8. **While offline,** writes stay Pending up to the cap; then writes wait. Failed Commits retry
   with a growing delay (5 s up to 60 s), and the waiting writes go through once one lands.

### 5.6 Writing together

- **Several writers.** Every Member of a Drive's Workspace, and every read-write Agent of the
  Drive, can Commit at any time. There is no Writer Lease
  ([ADR-0014](docs/adr/0014-several-writers-replace-the-writer-lease.md)).
- **Merging.** A Commit names the Head it started from. When another Commit moved the Head
  first, the Coordinator answers `head_moved` with the current Head. The client fetches the
  Manifest nodes that changed and merges path by path against the Head both Commits started
  from:
  - a path only one side changed takes that side's version, so changes to different files
    always merge;
  - a path both sides changed takes the version of the Commit that lands last, whether it is
    an edit, a delete or a rename.

  It then Commits again on top of the new Head. Every retry is one more 0G transaction.
  Nothing tells the writer whose version of a path was replaced, and the alpha has no way to
  get that version back.
- **Live Sync** ([ADR-0020](docs/adr/0020-live-sync-over-durable-object-websockets.md)).
  Every mount keeps a WebSocket to its Drive's Durable Object, which says what the Head is
  first, then pushes each Head move. The mount switches to the new Head for every path it
  has nothing Pending for, within seconds and with no remount. A mount that loses the
  connection reconnects and reads the Head again. After each of its own Commits, a mount
  asks for the Head again before it follows any more moves, since a move pushed just before
  its Commit can arrive after it.
- **Removal** ([ADR-0017](docs/adr/0017-new-drive-key-generation-on-removal-without-re-encryption.md)):
  1. An Admin removes a Member, in the app or in Clerk's dashboard, or removes an Agent. The
     Coordinator refuses them at once and pushes "removed" to their mounts. Those unmount, say
     why, and forget the keys.
  2. The Coordinator marks the Workspace as needing a new Drive Key Generation and pushes that
     to the remaining mounts. The first remaining Member's app to see it makes the new
     generation and stores it, only if the Workspace is still at the old one; the others
     fetch it. For a removed Member that is a new Workspace Key and a new Drive Key for every
     Drive. For a removed Agent it is a new Drive Key for each of its Drives.

     The Workspace Key and the Drive Keys live in separate Durable Objects, so they are
     stored one after the other. The app stores the new Workspace Key first, sealed to every
     Member left and holding the previous one encrypted under it, so the newest Workspace
     Key opens every older one. Each Drive then gets its new Drive Key wrapped under it,
     through the same step as for a removed Agent: the app makes it for the Drive it mounts,
     then for every other Drive of the Workspace that needs one, so a Drive nobody mounts,
     as one only Agents write to, gets it too. A Drive an app didn't reach stays marked, and
     the next Member's mount finishes it. A Member's app that meets a Drive Key wrapped under
     a newer Workspace Key than it has fetches that Workspace Key first. The new Workspace
     Key is sealed only to the Members Clerk still counts, so a Member whose webhook never
     arrived gets none, and the keys kept for anyone else are dropped. Only a Member removed
     after a Workspace Key was sealed to them starts a new generation, and a removal webhook
     for an account Clerk counts as a Member again changes nothing.
  3. The Coordinator refuses Head moves sealed with an older generation (`old_generation`).
     The writer seals its Pending data again under the new one and Commits again, so nothing
     is lost.

  Nothing is encrypted again. A removed Member who deliberately kept a key can still read what
  was Committed before the removal, and a new Member can read the whole history.
- **Agents** ([ADR-0018](docs/adr/0018-agent-tokens-carry-a-clerk-api-key-and-the-agent-private-key.md)):
  an Admin creates an Agent in the app for chosen Drives of the Workspace, each read-only or
  read-write. The Admin's Mac makes the Agent's key pair and seals each chosen Drive Key to it.
  The Coordinator creates a Clerk API key for it. The app shows the Agent token once, and the
  sandbox gives it to the Linux CLI as `SLASHFS_AGENT_TOKEN`. The token is `sfagent1_`
  followed by the Agent's 32-byte X25519 secret key and the API key, in URL-safe base64
  without padding, so it pastes as one shell word. A read-only Agent's mount is
  read-only, and its Head moves are refused. Tokens don't expire. Removing the Agent revokes
  its API key at once.
- **Another Mac.** A Mac on the same Apple Account gets the Master Key through iCloud Keychain,
  so signing in is enough. A Mac without it asks for the Recovery Key, as the 24 words or the
  code, and checks it by opening the personal Workspace Key before storing anything. A wrong
  key stores nothing.

### 5.7 Mounting at login

- The app registers its own executable as an `SMAppService.agent` job with `RunAtLoad`,
  `KeepAlive = {SuccessfulExit: false}`, `LimitLoadToSessionType = Aqua`,
  `ProcessType = Interactive` and `ExitTimeOut = 50`, through "Launch at login" in Settings
  (on by default). launchd starts the app at every login, and it mounts every Drive whose
  toggle is on at `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive ID>` (ADR-0021),
  with the Master Key from the Keychain
  ([ADR-0013](docs/adr/0013-macos-app-runs-the-client-in-process.md)).
- launchd starts the app again if it crashes or exits with a non-zero status, but not after
  it exits 0. It restarts at once if the app ran at least 10 s, and otherwise 10 s after it
  started. So Quit, Sign Out and every other deliberate stop exit 0. A killed app leaves a
  `hard` mount on a dead server; the restart force-unmounts it first, then mounts the Drives
  again, writable.
- Only one copy runs. While the job runs, opening the app from Finder reaches the running
  copy. While it doesn't, the copy Finder starts runs `launchctl kickstart` on the job and
  exits 0, before it touches the Keychain or a mount.
- At a logout, restart or shutdown, loginwindow sends the Quit Apple Event with one of six
  reasons: `logo`, `rlgo`, `rrst`, `rest`, `rsdn` or `shut`. With nothing Pending, the app
  unmounts every Drive and exits 0 at once. While anything is Pending, it replies
  `terminateCancel`, which stops the request. It then unmounts every Drive, even with files
  open, and opens the wait window (§5.8). Once nothing is Pending, the app exits 0, and
  loginwindow carries on with the request it stopped. The app doesn't send the request again:
  loginwindow rejects a new request while the stopped one is in flight.
- Only a regular app can stop the request. loginwindow asks menu bar-only (`LSUIElement`) apps
  to quit only after its point of no return, and doesn't wait for their answer. So while
  anything is Pending, the app switches to `NSApp.setActivationPolicy(.regular)`, with a Dock
  icon. Once nothing is Pending, it switches back to `.accessory`.
- While the request is stopped, launchd sends no SIGTERM, and certificate checks through macOS
  (`trustd`) keep working. So the Client checks TLS certificates through
  `rustls-platform-verifier`, and certificates the user added to macOS keep working. This rests
  on 3 logouts and 1 restart. Shutdown was not run, and is assumed to behave like logout
  ([ADR-0013](docs/adr/0013-macos-app-runs-the-client-in-process.md)).
- macOS shows its own alert next to the wait window: "“slashfs” interrupted logout." and "To
  continue logging out, quit “slashfs”.", or the same for restart and shutdown, with a Try
  Again button. Try Again sends the Quit Apple Event again, and the app cancels it again while
  anything is Pending. loginwindow's 45 s "failed to quit" timer changes nothing while that
  alert is open. Apps after slashfs in loginwindow's list stay open until the app exits.
- Paths that send only SIGTERM, with no Apple Event, can't be stopped: `launchctl bootout`,
  `sudo shutdown` and MDM. On a SIGTERM the app unmounts every Drive and has 45 s from the
  SIGTERM to Commit what is Pending. launchd kills it 50 s after the SIGTERM. While it Commits,
  a record of the Pending byte count sits in `~/Library/Application Support/slashfs/`. If the
  Commit fails, runs out of time or is killed, the next start finds the record and tells the
  user, in a notification, how much was lost on which Drive.
- The app holds everything a Commit needs, the session included, in memory before any quit
  arrives, and reads nothing from the Keychain once it starts quitting.
- The next login of the same user waits until the app has exited, so the app exits as soon as
  nothing is Pending.
- The app writes no log file, since messages name Drives. What the user must see goes to a
  notification.

### 5.8 The macOS app

A SwiftUI menu bar app (`MenuBarExtra`, native menu style) for macOS 14 and later, signed
with a Developer ID and notarized. It runs the Client, NFS server included, in its own
process, through `slashfs-ffi` (§4.1). While anything is Pending, it also shows a Dock icon,
so that it can stop a logout, restart or shutdown (§5.7).

- **Builds and networks.** The network is fixed per build: Debug talks to Galileo as
  `com.slashfs.app.dev`, Release to mainnet as `com.slashfs.app`. The UI has no network
  setting. The two builds install side by side and share no Keychain items or login items.
- **Secrets.** The session, the Master Key and the device ID live in the data protection
  keychain under the app's own access group, which needs a provisioning profile. The Master
  Key is a synchronizable item, so iCloud Keychain carries it to the user's other Macs; the
  session and the device ID stay on this Mac. Debug builds signed ad hoc use the login
  keychain, which doesn't sync. The dev CLI keeps its own sign-in in the legacy keychain.
- **Onboarding** at first launch
  ([ADR-0019](docs/adr/0019-master-key-synced-by-icloud-keychain-and-recovery-key-shown-in-the-app.md)):
  1. Sign in with Clerk in the system browser.
  2. On a person's first sign-in, name the first Drive. The app creates the Master Key, the
     account key pair and the personal Workspace. On a Mac whose Keychain already has the
     Master Key, through iCloud Keychain, this step is skipped, and the user picks which of
     the account's Drives to mount. On a Mac without it, for an account that already exists,
     the app asks for the Recovery Key (§5.6), then the user picks Drives.
  3. Explain the network-volume prompt (§8).
  4. Mount the Drives and open them in Finder.
- **Menu.** A top line says "Uploading 12.4 MB…" while anything is Pending and "All changes
  uploaded · 10:41" otherwise. The menu bar icon carries a badge while anything is Pending.
  Under it is each Drive the account can reach, grouped by Workspace when the account belongs
  to a shared one, with:
  - its state: mounted or not mounted;
  - what is not yet uploaded, and when it last uploaded;
  - a submenu with "Open in Finder" and the "Mounted" toggle.

  Then "New Drive…" (a new Drive starts toggled on, in the Workspace the user picks once
  they belong to a shared one), "Agents…" for Admins, "New Workspace…" while the account
  may make one, "Invite Member…" for an Admin of a shared Workspace, the account with Sign Out,
  Settings and Quit. The app remembers each Drive's toggle and mounts the toggled
  ones at launch.
- **Invite Member…** asks for an email address, and the Workspace when the user is an Admin
  of several. It says first that if they accept, they will read and change every Drive in the
  Workspace, and see its past versions too, files deleted before they joined included. It
  says "Invitation sent" whether or not anyone uses slashfs with that email. Clerk emails
  the invitation too.
- **Invitations.** Each Invitation waiting for the user shows at the top of the menu as
  "Invitation to Acme", from the Admin who sent it, with Accept and Decline. Nothing else of
  the Workspace shows. Accept opens Clerk's link in the browser, and the menu lists the Drives
  every 10 seconds until Clerk says the user joined. It then says they are joining the
  Workspace until an Admin's app lets this Mac in, and its Drives then list. The app lists the Drives again
  every 5 minutes while signed in, without the menu showing it, so new Invitations show and
  an Admin's app seals the Workspace Key to the Members who joined. If the Invitations can't
  be read, the Drives still list, with none.
- **Notices.** When the account is removed from a Workspace, a notification names the
  Workspace and says each of its Drives was unmounted from this Mac, and how much of what
  wasn't uploaded is lost. The Drive's toggle goes off, and the Drives are listed again, so
  the Workspace's leave the menu.
- **Agents window** (Admins only): lists the Agents of every Workspace the user is an Admin
  of, newest first, each with its name, its Drives, their access and when it last connected.
  "New Agent…" asks for a name and, for each Drive of those Workspaces, "Not used",
  "Read-only" or "Read and write", and an Agent's Drives must all be of one Workspace. It
  then shows the Agent token once with Copy, with the window kept out of screen sharing.
  "Remove" removes the Agent after a warning that its token stops working at once.
- **Wording.** The UI says "uploaded", never "saved", "Commit" or "Pending", since a file is
  already saved once it is encrypted in RAM (ADR-0005). It names Members by their account name.
- **Quit, Sign Out and updates** unmount every Drive and wait until nothing is Pending. A
  window shows what each Drive has left to upload. "Quit Anyway" discards it after a
  warning. Sign Out then deletes the session but keeps the Master Key, so signing back in on
  this Mac needs no Recovery Key.
- **Logout, restart and shutdown** wait in the same window while anything is Pending (§5.7).
  Its heading is "Uploading before logging out", "Uploading before restarting" or "Uploading
  before shutting down". The wait has no time limit and no Cancel button, because loginwindow
  keeps the stopped request in flight until the app quits. The only button is "Log Out
  Anyway…", "Restart Anyway…" or "Shut Down Anyway…". It opens a warning, such as "Log out
  without uploading?" with Log Out Anyway and Keep Waiting. A request that arrives during a
  wait, such as the one Try Again sends, joins it, and the window words itself after the latest
  request. Once nothing is Pending, the app quits, and the Mac logs out, restarts or shuts down.
- **Settings:** Launch at login, check for updates automatically, "Show Recovery Key", and
  About. "Show Recovery Key" shows the 24 words and the code on one screen, each with Copy.
  The app reminds the user to copy it, with "Copy Your Recovery Key…" in the menu, while
  their account has opened Drives on only one Mac and they haven't copied it. Each Mac
  records its random device ID with the Coordinator at its first mount (§4.2). There is no "Remove This Mac…": deleting the synced Master Key
  would delete it on every Mac, so giving a Mac away means erasing it. The mount location is
  not configurable.
- **Distribution.** A notarized DMG. The app updates itself with Sparkle 2 from a signed
  appcast. Releases are built, signed and notarized by `apps/macos/scripts/release.sh` on a
  developer's Mac; CI builds the app unsigned and runs its tests on every PR.
- **Sign-in** uses the same Clerk flow and OAuth application as the dev CLI (§4.2).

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
| Logout, restart or shutdown while anything is Pending | stopped until nothing is Pending; no time limit |
| Quitting on SIGTERM alone (§5.7) | 45 s to Commit, from the SIGTERM; launchd `ExitTimeOut` 50 s |
| Quota | none; uploaded bytes counted per account |
| Membership cache | 5 minutes, dropped at once by Clerk's removal webhook |
| Agent API key cache | 5 minutes, dropped at once when the Agent is removed |
| Mount options | `locallocks`, `rsize=1048576`, `wsize=262144`, `hard`, `actimeo=1` |
| Live Sync | ping after 20 s without a word, lost after 10 s more; reconnect after 1 s, doubling to 30 s |
| NFS FSINFO | advertises a 1 MiB preferred read size (`nfsserve` defaults to 124 KiB) |
| FUSE mount (Linux) | names and attributes cached 1 s, and a file's cached pages dropped when its size or time changes (`auto_inval_data`), even while open; writes and read-ahead up to 1 MiB; 16 threads |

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
  transaction needs a key, and the Coordinator sends it.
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
  data, up to the Pending buffer cap. The app's menu shows how much is at risk.
  Logging out, restarting or shutting down waits until everything is uploaded, unless the user
  chooses to go on without uploading. A shutdown with no Quit Apple Event, such as
  `sudo shutdown`, gives the app at most 45 s to Commit; what it can't Commit in that time is
  lost, and the next login says so.
- **"Open without downloading first"** is bounded by the user's connection and by 0G storage
  node latency. Phase 0 sets the bar.
- **"Private"** holds for content and names. 0G observers can still see Pack sizes, timing, and
  that uploads share a Drive ID tag. All Packs come from one sponsor wallet. Every Member and
  every Agent of a Drive can read all of it, including its past versions. Removal stops a
  Member or Agent reading anything Committed afterwards. It can't take back what they could
  read before: a removed Member who kept a key can still read the Packs Committed before the
  removal, and V1 can't delete them. Agents usually send what they read to their model
  provider, which end-to-end encryption doesn't cover. Files such as `.env` are uploaded like
  any other file.
- **"Verifiable"** covers Packs: their Merkle roots are on chain, and storage nodes must prove
  what they serve against them. The Head lives in the Coordinator, not on chain.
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

- Default mount point is `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive ID>`, because
  `/Volumes` needs root, and so that two Drives with one name never share a folder
  (ADR-0021). The account is the Clerk user ID, or `agent_` and the Agent ID for an Agent.
- The alpha ships as a notarized DMG of the macOS app, signed with an Apple Developer ID and
  updated through Sparkle. The Linux CLI ships on GitHub Releases as static musl binaries for
  x86_64 and arm64, built for 0G mainnet from each `v<version>` tag. It needs FUSE 3
  (`/dev/fuse`, and `fusermount3` for a user other than root) and CA certificates. The macOS
  CLI is not distributed.
- FUSE works in E2B, Daytona, Vercel Sandbox, Cloudflare Sandbox, Fly Machines and full GitHub
  Actions runners. Plain Docker needs `--device /dev/fuse --cap-add SYS_ADMIN`, plus
  `--security-opt apparmor=unconfined` on a host with AppArmor (Docker's default profile refuses
  the mount; checked on Ubuntu 24.04), and Modal needs its VM runtime.
- "Show Recovery Key" asks for the Mac's login password or Touch ID first.
- The macOS app supports Apple Silicon only (§3).
- Drive names are only stored sealed with the wrapped Drive Key, and file names only inside
  encrypted Manifest nodes.
- Logs never contain file names or content.

## 11. After the alpha

0G Storage V2 (once it is on mainnet, and if it keeps a record on chain), approving a new device
from one that has the key, passkeys, a version browser, Drive fork, garbage collection with Pack
compaction, storage renewal, a durable-save mode (UNSTABLE writes plus COMMIT), an FSKit mount
(an extension of the macOS app), MCP and `pull`/`push` for sandboxes without FUSE, people on
Linux and Windows (libfuse; WinFSP or ProjectedFS), folder sharing and read-only Members,
checking public keys between people, billing and a quota.
