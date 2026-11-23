# Should slashfs target AI agents first? FlashDrive, Space, and what sync and sharing cost

Researched 2026-11-21 from first-party pages, docs, contracts and launch posts. Every external
claim links to its source. Prices and token rates change often; recheck before quoting them.

## Bottom line

- FlashDrive and Space already ship sharing and multi-writer collaboration for agents. Neither
  is end-to-end encrypted, and neither offers anything verifiable. Encryption plus a vendor-proof
  history is the gap slashfs can own. Sharing by itself only gets slashfs to parity.
- Agent data is small, so slashfs stores less of it. It is not cheaper to serve, though. slashfs
  pays per Commit, in gas and in seconds, and agents Commit far more often than media users do.
  Storage on 0G is so cheap that media is where slashfs makes its margin.
- Agents-first changes the roadmap more than the positioning. Agents run on Linux, in sandboxes,
  headless, through a CLI, an SDK or MCP. Today slashfs ships only a macOS menu bar app, and its
  CLI is internal (ADR-0013).
- Recommendation: put agents first, starting inside the 0G ecosystem, and keep media second. The
  alpha should ship sharing and live sync, plus a minimal multi-writer story (options in §6).
  Leave the marketplace until sharing has users.

## 1. The two competitors

| | FlashDrive (flashdrive.ai) | Space (spacefs.com) | slashfs today |
|---|---|---|---|
| Pitch | "A shared drive for AI agents", for teams running many agents ([home](https://flashdrive.ai/)) | "The infinite AI-native filesystem", for you, your team and your agents ([home](https://spacefs.com/)) | Zero-disk, end-to-end encrypted drive on 0G |
| First market | Teams of coding agents on laptops and in cloud sandboxes ([YC launch](https://www.ycombinator.com/launches/XiG-flashdrive-a-shared-drive-for-your-team-and-all-your-ai-agents)) | Video, marketing and AEC teams ([press release](https://markets.businessinsider.com/news/stocks/space-raises-2-4m-led-by-a16z-speedrun-to-build-the-ai-native-filesystem-for-humans-and-agents-1036470963)) | Closed alpha, 5–20 invited users (SPEC §1) |
| Mount | macOS and Linux (FUSE); Windows only through the CLI ([compare](https://flashdrive.ai/compare/cloud-drives/)) | macOS FSKit or loopback SMB, Linux FUSE 3, Windows WinFSP through the SDK ([docs](https://docs.spacefs.com/start/mount.md)) | macOS loopback NFS |
| Agent access | MCP, CLI, Python SDK, REST; sandbox tokens scoped to a folder, read or read-write, 5 min–12 h ([blog](https://flashdrive.ai/blog/a-thousand-sandboxes-walk-into-a-folder/)) | S3 endpoint, SDKs in TS, Python, Go and Rust; forks as agent sandboxes ([llms.txt](https://docs.spacefs.com/llms.txt)) | None shipped |
| Concurrent writers | Writes name their base revision (`stale_version` otherwise); text and CSV merges, conflict copies ([blog](https://flashdrive.ai/blog/your-agents-already-work-as-a-team/)) | Last writer wins with both versions kept; optional `If-Match` preconditions ([docs](https://docs.spacefs.com/guides/concurrency.md)) | One writer per Drive (ADR-0011) |
| Sharing | Organisations, workspaces, human collaborators ([pricing](https://flashdrive.ai/pricing)) | Public links, upload requests, shared workspaces ([pricing](https://spacefs.com/#pricing)) | None |
| Versions | Every save makes a revision; deletes recoverable for 1 h; branching on the roadmap ([roadmap](https://flashdrive.ai/roadmap/)) | Every write is a version; restore by time; copy-on-write drive forks ([architecture](https://docs.spacefs.com/how-it-works/architecture.md)) | Every Commit is a full version; no browser yet |
| Encryption | At rest only. "Not represented as end-to-end encrypted or as providing independent customer control of encryption keys" ([privacy](https://flashdrive.ai/privacy/)) | In transit and at rest; content goes to search and AI processing providers ([privacy](https://spacefs.com/privacy/)) | Client-side XChaCha20-Poly1305; vendor and storage nodes see only ciphertext |
| Verifiable | No claims ([security](https://flashdrive.ai/security/)) | No claims | Packs committed on 0G, Head rebuildable from chain tags (SPEC §5.2) |
| Backend | Unnamed cloud ([terms](https://flashdrive.ai/terms/)) | S3-compatible, R2 in examples ([docs](https://docs.spacefs.com/llms-full.txt)) | 0G Storage |
| Price | Free 10 GB; $20/mo for 500 GB; $50/seat for 1 TB pooled; agents need no seat; activity units for reads and writes ([pricing](https://flashdrive.ai/pricing), [terms](https://flashdrive.ai/terms/)) | $15/mo for 1 TB; $30/member for teams; extra 500 GB costs $6 ([pricing](https://spacefs.com/#pricing)) | No billing in the alpha |
| Company | YC, pivoted from WonderSearch; launched about 2026-11-18 ([YC](https://www.ycombinator.com/companies/wondersearch)) | $2.4M pre-seed led by a16z Speedrun; about 100 beta users in August 2026 ([press release](https://markets.businessinsider.com/news/stocks/space-raises-2-4m-led-by-a16z-speedrun-to-build-the-ai-native-filesystem-for-humans-and-agents-1036470963)) | — |

The wider agent-storage field is crowded too. It includes Archil, Turso AgentFS, Fast.io, Google
Filestore agent volumes, and the volumes that Daytona, E2B and Modal bundle with their sandboxes
([Archil](https://archil.com/guides/storage-for-agents/what-archil-does),
[AgentFS](https://docs.turso.tech/agentfs/introduction), [Fast.io](https://fast.io/pricing/),
[Filestore](https://docs.cloud.google.com/filestore/docs/agent-volumes-overview),
[Daytona](https://www.daytona.io/docs/volumes)). None of them is end-to-end encrypted with keys
the customer holds. Turso's local encryption
[does not work together with cloud sync](https://github.com/tursodatabase/agentfs/blob/main/MANUAL.md).

## 2. Checking the assumptions

**"They need to add sharing so agents can collaborate."** They already have it. FlashDrive is
built around sharing: folder-scoped tokens, concurrent writers, and merges. Space has forks,
preconditions and team workspaces. Sharing is the entry ticket. Encryption is the difference.

**"I don't know if they have encryption."** Neither has end-to-end encryption. FlashDrive says so
in its privacy policy. Space sends file content to AI and search processors so it can index and
preview it. Both use that server-side access to build features: FlashDrive's grep and regex
search across the drive ([blog](https://flashdrive.ai/blog/search-like-you-write-code/)), and
Space's search and previews. slashfs can't run those on its servers, so search has to run on the
client.

**"Agents are cheaper to serve than multimedia users."** Only half true.

- *Bytes:* agent data is small. Letta caps memory at 5–50 MiB
  ([docs](https://github.com/letta-ai/letta-docs-md/blob/main/configuration/memory/index.md)), and
  Archil's example agent workspace is 5 GiB. One minute of 4K ProRes 422 can be more than 4.4 GB
  ([Apple](https://support.apple.com/en-by/guide/final-cut-camera/dev14d309a3f/2.4/ios/26.6)).
- *But bytes cost almost nothing on 0G.* The mainnet contract config works out to 0.129 0G per GiB
  for 12 months on the Turbo flow
  ([config](https://raw.githubusercontent.com/0gfoundation/0g-storage-contracts/main/src/networks/zerog_mainnet_contract_config_turbo.ts)).
  At [$0.1126 per 0G](https://www.coingecko.com/en/coins/0g), that is about $0.0012 per GiB-month,
  or about $1.2 per TB-month. R2 costs $15 per TB-month and S3 $23. Space sells 1 TB for $15 and
  FlashDrive sells 500 GB for $20. A 1 TB media user leaves a wide margin. (0G's blog quotes
  [$11/TB/month](https://0g.ai/blog/0g-storage-vs-filecoin-arweave), which disagrees with the
  contract maths. Confirm on mainnet before pricing.)
- *What an agent costs is Commits.* Every Commit is a 0G transaction that the sponsor wallet pays
  for, about 0.002 0G or $0.000225 (SPEC §7). An agent that writes continuously can Commit about
  every 5 s, which is 720 Commits an hour or about $0.16. Archil saw agents active about 2 hours a
  day ([source](https://archil.com/guides/storage-for-agents/what-you-pay-for)). At that rate one
  agent costs about $10 a month in gas, against a few cents for its bytes. Fifty agents on one
  team would be $500 a month. That is more than FlashDrive's whole Team price.
- *Agents are also slow on this design.* Agents run git, npm and SQLite, which make thousands of
  small reads. Archil measured git checkout at 1.06 s on its disk against 46.9 s on EFS, because
  each file costs a round trip
  ([source](https://archil.com/guides/evaluating-storage/how-fast-is-it-on-small-files)). slashfs
  aims for a cold read of p50 ≤ 500 ms from 0G (SPEC §9), so a cold checkout of 2,000 small
  files could take minutes. A Commit takes up to 10 s to become visible.

So agents cost slashfs less in storage and more in operations and engineering. Media is the
better fit for the current architecture. Agents are the better market.

**"0G users are mostly AI agents, so the ecosystem is an easy market."** Partly true, and still the
best distribution channel on offer:

- The ecosystem has 350+ projects, 90+ of them on 0G Storage
  ([H1 2026 update](https://0g.ai/blog/0g-ecosystem-update-h12026)).
- 0G funds builders through the
  [$88.88M Ecosystem Growth Program](https://0g.ai/blog/0g-ecosystem-program) and the
  [Apollo accelerator](https://www.globenewswire.com/news-release/2026/10/28/3390514/0/en/0g-and-xbuilders-issue-final-call-for-20m-apollo-ai-accelerator-cohort-2.html),
  up to $2M per startup.
- 0G's own agent standard, Agentic ID (ERC-7857), keeps encrypted agent data on 0G Storage and
  re-encrypts it for each new owner ([docs](https://docs.0g.ai/concepts/agentic-id)). slashfs's
  wrapped Drive Keys fit that model directly.
- The rivals inside the ecosystem are hackathon-grade memory and file apps. No mounted drive on
  0G was found.

There are three caveats:

- The ecosystem is small next to the mainstream agent market. Its builders are crypto-native and
  may expect a wallet sign-in and payment in 0G, not Clerk accounts.
- Mainstream agent developers don't choose storage because it is on a blockchain. For them, "on
  0G" has to read as "nobody, including us, can read or rewrite your data".
- Data on 0G expires after about 12 months unless it is renewed
  ([ChunkLinearReward](https://raw.githubusercontent.com/0gfoundation/0g-storage-contracts/main/contracts/reward/ChunkLinearReward.sol)).
  Storage renewal is not in the MVP (SPEC §11). Long-lived agent memory makes renewal urgent.

## 3. What slashfs can own

These are the features that FlashDrive and Space can't add without rebuilding.

1. **Content the vendor can't read.** Keys stay on the user's and the agent's machines. This is
   only true up to the model: an agent sends what it reads to its LLM provider. The honest claim
   is "your storage vendor and the storage network can't read it".
2. **History the vendor can't rewrite.** Every Commit is a 0G transaction tagged with the Drive ID.
   For an audit trail that holds, the Head must be verifiable too. Today it lives only in a
   Durable Object, which slashfs controls. The fix is to have clients sign each Head, and anchor
   Heads on chain from time to time.
3. **Attribution of each change.** With per-agent keys, every Commit can name the agent that made
   it ("agent B wrote this file at 10:41, based on agent A's version"). Multi-agent teams lack this
   today. FlashDrive and Space log activity, but only on their own servers.
4. **Transfer and sale of encrypted state.** Handing a Drive to a new owner means re-wrapping one
   key, the same operation as an ERC-7857 transfer. This is what makes the later marketplace
   possible.
5. **Cheap bytes,** which give the media segment a margin.

Positioning for agents: **"A shared drive for agents that nobody else can read, with a history
nobody can rewrite."**

## 4. What agents-first changes in the roadmap

| Need | Status today | Why agents need it |
|---|---|---|
| Linux client (FUSE), headless | Planned | Agents run in Linux sandboxes and CI |
| Published CLI and SDK, plus an MCP server | CLI internal by ADR-0013 | Cloud agents can't mount; FlashDrive and Space both ship these |
| Non-interactive sign-in (agent tokens) | Browser sign-in through Clerk | A sandbox can't open a browser or type a Recovery Phrase |
| Sharing with other accounts and agents | None | Collaboration |
| Live sync | Post-MVP (SPEC §11) | Readers stay on the Head they mounted, so they never see a teammate's new file |
| More than one writer | One Writer Lease per Drive | Several agents writing in one Drive |
| Small-file speed | One round trip per file | git, npm and SQLite |
| Storage renewal | Post-MVP | Agent memory has to outlive 12 months |

On macOS there is one more agent problem. Processes with no app to show the network-volume
prompt, such as launchd jobs, cron and SSH sessions, can fail with `EPERM` (SPEC §8). That is how
many agents run.

Two small-file fixes fit the current design:

- **Inline small files** in their Manifest node, so listing a folder fetches its content too.
- **Fetch the whole Pack.** Files Committed together share a Pack, so a read of one file can
  fetch the Pack's neighbouring Chunks as well. Today a cold checkout costs one round trip per
  file. With this it costs one per Pack.

## 5. End-to-end sharing: what it costs

Sharing with end-to-end encryption is harder than sharing with server-side keys. Each item below
is a decision the alpha has to make.

- **Keys for recipients.** Each account and each agent needs a key pair, for example X25519
  derived from the Master Key. Sharing a Drive wraps its Drive Key to the recipient's public key.
  The Coordinator stores the wrapped copies and never sees the key itself.
- **Read access is cryptographic only.** Packs on 0G can be fetched by anyone, so the Coordinator
  can't stop a reader who holds the key. The Coordinator can enforce only *write* access, by
  refusing to move the Head (as ADR-0011 already does).
- **Revocation is partial.** Whoever has held a Drive Key can read every Pack encrypted under it
  for as long as 0G keeps that Pack. Revoking a member means rotating to a new key for future
  Commits. That needs key epochs (the MVP has no key rotation, SPEC §5.1). It also breaks
  deduplication across epochs, because Chunk IDs are keyed (ADR-0002). Old data stays readable to
  the revoked member unless it is re-encrypted and uploaded again, which costs storage fees.
- **Granularity.** There is one key per Drive, so the unit of sharing is the Drive. Sharing a
  single folder needs a key per subtree. FlashDrive offers folder-scoped tokens, but sharing whole
  Drives is enough for the alpha.
- **Agents in cloud sandboxes** must hold the Drive Key in the sandbox. A short-lived agent key
  scoped to one Drive limits the damage if a sandbox leaks, but it can't undo what that agent
  has already read.
- **Server-side features are lost.** Search, previews and merges have to run on the client.

## 6. Sync and collaboration in the alpha: options

| Option | What users get | Cost to build | Trade-offs |
|---|---|---|---|
| **A. Live readers, one writer, many Drives** | Each agent writes its own Drive and mounts teammates' Drives read-only, following their Head live through the Durable Object push SPEC §11 already plans. Lease handover stays for humans. | Smallest. The Durable Object already holds the Head and lease. | No shared writable folder, so agents use a mailbox pattern. Easy to explain, and conflict-free. |
| **B. Several writers with compare-and-swap and client merge** | Several agents write one Drive. A Commit that loses the Head compare-and-swap fetches the new Head, merges the Manifest trees on the client, and Commits again. Different paths merge, and a clash on the same file leaves a conflict copy. | Large. The tree merge runs on the client, because the Coordinator can't read Manifests. Every retry is another 0G transaction. | Matches FlashDrive. Conflicts cost gas and seconds, and contention between many agents gets expensive. |
| **C. Encrypted change log in the Durable Object, checkpointed to 0G** | Changes reach other mounts in under a second. Chunks still go to 0G, and the Manifest is checkpointed to 0G every N seconds or N changes. | Large; it changes ADR-0003 and ADR-0005. | Removes the per-Commit gas and latency problem from §2, and makes B cheaper to run. Recent changes live only in the Durable Object (encrypted) until the checkpoint, so the history is verifiable only up to the last checkpoint. |

Recommended alpha cut: **A plus sharing**, built so that B or C can follow:

- share a Drive with an account or an agent, read-only or read-write;
- live Head following for readers;
- agent tokens and a Linux headless client with a CLI;
- client-signed Commits for attribution.

That delivers collaboration that holds up, without promising merges the design can't yet make
cheap. If design partners say a Drive per agent is unworkable, build C before B. C fixes cost
and latency for every agent workload, and B alone does not.

What the alpha gives up under this cut: FlashDrive-style concurrent edits to the same folder,
folder-level sharing, and clean revocation.

## 7. The agent marketplace

The marketplace can wait until people actually share Drives. A marketplace needs two sides, and
the primitives it would rest on (transferable Drives, re-wrapping keys for a buyer, signed
history as provenance) are the ones §3 and §6 build anyway. A buyer who has a key can copy what it
opens, so nothing stops resale once a sale is made. ERC-7857 has the same limit. Selling
*access to updates*, a subscription to a live Drive, is easier to defend than selling a
snapshot. Before building a marketplace, check whether 0G's own Agentic ID marketplace work
covers it.

## 8. Open questions

- What the real 0G storage price is on mainnet ($1.2 or $11 per TB-month), and what the renewal
  rule is.
- Whether 0G ecosystem builders want Clerk accounts, or a wallet sign-in with payment in 0G.
- Whether design partners will accept one Drive per agent (option A).
- How much gas the sponsor wallet will spend per agent at real Commit rates. Measure it in the
  alpha.

## Sources

The links above are the sources. The in-repo facts come from `SPEC.md`, `GLOSSARY.md` and
`docs/adr/0002`, `0003`, `0004`, `0005`, `0011` and `0013`.
