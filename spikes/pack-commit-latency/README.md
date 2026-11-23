# Spike: Pack Commit latency and 0G retention (issue #3)

A throwaway Phase 0 spike. It measures how long each step of a Commit takes when a
64 MiB Pack is uploaded to 0G Storage with the official Rust SDK, and compares one
`batchSubmit` of two Packs against two single submissions. It also reports the gas
and storage fee per Pack. The 0G **retention** question is answered separately, from
0G's contracts — see [`FINDINGS.md`](FINDINGS.md).

This crate is standalone on purpose (it is not part of the eventual Cargo workspace in
SPEC §4.1) so it can be deleted once Phase 0 is signed off. See ADR-0004 and SPEC §5.5,
§7, §9 for the design it is checking.

## What it times

Each step of SPEC §5.5's Commit pipeline, measured separately:

1. Build the Pack and compute its Merkle root locally.
2. Submit the Flow transaction. (In production the Coordinator signs this from the sponsor
   wallet, SPEC §4.2; the spike has no Coordinator, so it signs directly with `--key`.)
3. Wait for the transaction receipt.
4. Wait for the storage nodes to see the log entry (the SDK polls at 1 s).
5. Upload the Pack's 256 KiB segments.
6. Wait until the Pack is finalized.

The total of steps 1–6 is compared against the SPEC §9 target of **≤ 10 s**. Note that
this total is a *lower bound* on the §9 metric ("Commit, start to Head moved"): it omits
the 2 s Pending-idle trigger that starts a Commit (SPEC §5.5 step 3) and the Head
compare-and-swap (step 4.6, the Coordinator's job). The tool prints this caveat, a ~1 s
per-wait poll-floor note, and a transfer-only estimate for step 5 (the raw upload step
includes one redundant Merkle rebuild the SDK does internally). See `FINDINGS.md`.

## Prerequisites

- A funded sponsor wallet private key on the network under test (0G for gas and the
  storage fee). On Galileo, top up at <https://faucet.0g.ai>.
- At least one storage-node URL (`--node`). Discover one from the network's indexer
  (`--indexer`, defaults per network) or the 0G docs.
- `protoc` on `PATH`. A transitive SDK dependency (`libp2p-core`) builds `.proto`
  files. If your Homebrew `protoc` is broken (abseil version skew), download a
  standalone build and point `PROTOC` at it — this repo was built that way:

  ```sh
  mkdir -p .tools && cd .tools
  curl -sL -o protoc.zip \
    https://github.com/protocolbuffers/protobuf/releases/download/v28.3/protoc-28.3-osx-aarch_64.zip
  unzip -o -q protoc.zip
  export PROTOC="$PWD/bin/protoc"
  ```

## Build

```sh
cargo build --release          # add PROTOC=... if your system protoc is broken
```

A `Cargo.lock` is committed. The 0G SDK pulls a yanked transitive crate (`core2`), which
only resolves from an existing lockfile — so **do not delete `Cargo.lock`** and build
with `--locked` if you want byte-for-byte reproducibility.

## Run

```sh
# Galileo testnet
./target/release/pack-commit-latency \
  --network galileo \
  --key    0x<sponsor-wallet-private-key> \
  --node   https://<a-galileo-storage-node> \
  --pack-mib 64

# 0G mainnet
./target/release/pack-commit-latency \
  --network mainnet \
  --key    0x<sponsor-wallet-private-key> \
  --node   https://<a-mainnet-storage-node>
```

`--key` also reads from `PROOFS_SPIKE_KEY` so it stays out of your shell history. Pass
`--no-batch` to skip the two-Pack `batchSubmit` comparison.

## Output

Per-step timings and the total for the single Pack, for the two-Pack `batchSubmit`, and
for a two-single-submit baseline (so the batch comparison is two-vs-two), each checked
against the ≤ 10 s target, plus a transfer-only estimate for the upload step, gas used,
effective gas price, and the storage fee paid, checked against SPEC §7 (~0.002 0G
gas/submission, ~0.129 0G storage fee/GiB). Copy the numbers into the issue #3 comment
under **Measured results**.

## Status

The tool builds and runs (`--help` and argument validation verified on macOS, arm64).
The **measured** Galileo and mainnet numbers require a funded wallet and live network
access, which this environment does not have — run the commands above to fill them in.
The retention acceptance criterion is already answered from source in `FINDINGS.md`.
