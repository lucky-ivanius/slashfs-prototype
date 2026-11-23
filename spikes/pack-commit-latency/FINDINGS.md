# Findings: Pack Commit latency and 0G retention (issue #3)

Phase 0 spike. Two questions: how long a Commit takes on 0G (and how `batchSubmit`
compares), and what 0G's actual retention rule is. The latency numbers need a funded
wallet and live network access (fill them in by running the tool — see `README.md`).
The retention rule is answered here from source and does not need the network.

## 1. Retention: does 0G data expire, and what does renewal cost?

**Short answer.** 0G storage is priced per year but is not rented in the
"pay-again-or-it-is-deleted" sense. A single up-front fee at submission funds a reward
pool that pays storage miners to keep serving the data. The on-chain log of a
submission is append-only and is never deleted or expired by the contracts. What is
finite is the *incentive* to keep a chunk mineable, not the data's right to exist. There
is **no renewal transaction and no renewal price** in the deployed contracts; "renewal"
is out of scope for the MVP anyway (SPEC §1).

This matches the SPEC §7 note that retention was unconfirmed and a Phase 0 item, and the
SPEC §8 honesty framing. It should be written up as: **data does not expire on a fixed
clock; persistence rests on the economic model continuing to pay miners, and there is no
user-facing renewal.**

### Evidence (from 0G source)

All line references are to `0gfoundation/0g-storage-contracts` at commit
`0dcef31fd6398c9aca7267dc5a7a9e1caf3a3581` (checked November 2026).

- **Pricing is annual, charged once at submission.**
  `contracts/utils/MarketSpec.sol:6` sets `ANNUAL_ZGS_TOKENS_PER_GB = 10`, and
  `FixedPrice.chargeFee` (`contracts/market/FixedPrice.sol`) moves the whole paid fee
  into the Reward module at submission time — `IReward(reward).fillReward{...}(...)`.
  There is one payment, at submission; nothing in the contract charges again later or
  marks data for deletion after a year.

- **The fee is a miner reward pool, released over a long horizon, not a lease.**
  `contracts/reward/Reward.sol` holds each pricing chunk's `lockedReward` and releases
  it to miners as they mine. Two release models exist:
  - `ChunkDecayReward` (`contracts/reward/ChunkDecayReward.sol`, `ANNUAL_MILLI_DECAY_RATE
    = 40` in `MarketSpec.sol:15`): the repo README describes this as releasing fees "at a
    half-life rate of 25 years" — i.e. the endowment is designed to pay out over decades,
    not to expire after the paid year.
  - `ChunkLinearReward` (`contracts/reward/ChunkLinearReward.sol`): releases linearly over
    an immutable `releaseSeconds`. After the deadline, `_baseReward` returns 0 — i.e.
    *rewards* stop, but there is no call that deletes or expires the stored data.
  - `OnePoolReward` (per `CONTRACT_PARAMETERS.md` §6 and the README): one pool with a
    `lifetimeSeconds_` window; the README's mainnet default enables `FixedPrice` + a
    one-pool reward with a mining window ("e.g. only data submitted in the last three
    months is eligible for mining"). The window governs which data miners are *paid* to
    prove, not whether old data is erased.

- **No expiry or delete path in the data layer.** The Flow contract
  (`contracts/dataFlow/Flow.sol`) is an append-only log of submissions; it has no
  function that removes or time-expires an entry. ADR-0004's "a Pack can only be renewed
  or dropped as a whole" is about *our* Manifest/GC design (post-MVP), not a 0G-enforced
  expiry.

### What this means for the design

- The SPEC §7 "Retention … not confirmed" line can be resolved: **confirmed — no fixed
  expiry, no renewal fee in the MVP's path.** The honest wording in SPEC §8 is the right
  framing: persistence depends on 0G's economics continuing to reward miners.
- Storage renewal stays out of scope (SPEC §1, §11), consistent with the above.
### The headline retention caveat: a finite mining window on mainnet

The 0G contracts README says that when the economic model is enabled, the mainnet-likely
configuration is `FixedPrice` as the Market and a **one-pool reward with a finite mining
window** ("only data submitted in the last three months is eligible for mining").
`OnePoolReward` takes a `lifetimeSeconds_` for its reward pool
(`CONTRACT_PARAMETERS.md` §6). So on mainnet the realistic rule is:

- The data log entry is never deleted or expired by the contracts.
- But once a chunk falls outside the mining window, miners stop being *paid* to prove
  they still hold it. Continued availability of that cold data then rests on nodes
  keeping it voluntarily, not on an enforced guarantee.

For proofs this is an **availability** risk, not a correctness one, and it is the real
answer to "does data expire?": not on a fixed clock, but the economic guarantee of
retrievability is time-boxed by the mining window. For the 5–20 user alpha this is
acceptable to watch rather than design around, but it belongs in the SPEC §8 honesty
notes and in any user-facing durability claim. Full confirmation of the mainnet-deployed
reward contract and its window length should come from the deployed addresses or 0G
staff before the alpha ships.

### Sources

- 0G storage contracts: <https://github.com/0gfoundation/0g-storage-contracts>
  (`MarketSpec.sol`, `FixedPrice.sol`, `Reward.sol`, `ChunkDecayReward.sol`,
  `ChunkLinearReward.sol`, `README.md`, `CONTRACT_PARAMETERS.md`).
- 0G docs, storage concepts: <https://docs.0g.ai/concepts/storage> — storage nodes are
  incentivized to store data on users' behalf (reward-driven persistence, not a lease).

## 2. Commit latency — measurement plan and expected shape

The tool (`src/main.rs`) times each SPEC §5.5 Commit step for one 64 MiB Pack and for a
two-Pack `batchSubmit`, and compares the total against the **≤ 10 s** SPEC §9 target. It
also reports gas used, effective gas price, and the storage fee, against SPEC §7
(~0.002 0G gas/submission, ~0.129 0G storage fee/GiB). For the batch question it runs
both a single `batchSubmit` of two Packs and the same two Packs as two separate submits,
so the comparison is apples-to-apples (two-vs-two).

**Read the measured numbers with three caveats the tool prints alongside them:**

- **The TOTAL is a lower bound on the SPEC §9 metric.** SPEC §9's target is "Commit,
  start to Head moved ≤ 10 s." The tool measures "first local build to finalized": it
  omits the 2 s Pending-idle trigger that *starts* a Commit (SPEC §5.5 step 3) and the
  Head compare-and-swap (step 4.6, the Coordinator's job). A printed PASS can still coexist
  with a full Commit that misses 10 s once those are added — budget for them.
- **~1 s per wait is poll granularity, not 0G latency.** The SDK's log-entry wait sleeps
  1 s before its first check, so steps 4 and 6 each have a ~1 s floor even against an
  instant node. Shrinking the Pack will not reduce this component.
- **Step 5 includes one redundant Merkle rebuild.** The SDK's `upload()` rebuilds the
  full-Pack Merkle tree and does a log-existence RPC before any bytes move, and that
  lands inside the step-5 timer (the pure-transfer function is private in the SDK). The
  tool pre-measures that rebuild and also prints a **transfer-only estimate** for step 5
  — use that figure when deciding whether the Pack size cap or Commit trigger needs to
  change.

What SPEC §7 lets us predict, pending real runs:

- **Dominant cost is the receipt + log-entry waits.** Block time is ~0.84 s and the SDK
  polls log-entry availability at 1 s intervals, so steps 3–4 are roughly 2–4 s combined
  in the good case — the main risk to the 10 s budget.
- **Segment upload of 64 MiB** is 256 segments of 256 KiB; on a 100 Mbps link the raw
  transfer alone is ~5 s, so steps 5–6 could by themselves threaten the budget. This is
  the number most worth measuring; if it blows the budget, the Pack size cap or the
  Commit trigger (SPEC §6) may need to drop below 64 MiB — call that out in the issue.
- **`batchSubmit`** should make the *submit* step for two Packs cheaper than two separate
  submits (≈95k extra gas per extra file, SPEC §7) and collapse two receipt waits into
  one, but it does not shrink segment upload. Expect batching to help gas and the submit
  step, not the upload-bound total. The tool reports both the batch and the two-single
  baseline so this can be confirmed directly.

### Measured results

> TODO: paste the tool's output here after running against Galileo and mainnet with a
> funded wallet. Record per-step timings, totals vs 10 s, gas, and storage fee for each
> network, and note any Pack-size-cap or Commit-trigger change the numbers imply.

| Step | Galileo (single) | Galileo (batch x2) | Mainnet (single) | Mainnet (batch x2) |
| :-- | --: | --: | --: | --: |
| 1. build Pack + root |  |  |  |  |
| 2. submit tx |  |  |  |  |
| 3. wait receipt |  |  |  |  |
| 4. wait log entry |  |  |  |  |
| 5. upload segments |  |  |  |  |
| 6. wait finalized |  |  |  |  |
| **total** |  |  |  |  |
| gas used |  |  |  |  |
| storage fee |  |  |  |  |
