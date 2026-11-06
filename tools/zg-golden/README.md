# zg-golden

Writes the golden vectors that check `slashfs-zg`'s 0G Merkle tree against the official 0G Rust SDK (ADR-0007). Storage nodes reject any segment whose proof doesn't match the root the Flow contract recorded, so the two trees must agree exactly.

For each sample size it records the file's Merkle root, the Flow submission `nodes`, and the proof of every segment. Before writing, it checks each data segment's proof the way a storage node does. The output is `crates/zg/tests/fixtures/merkle.json`, which `crates/zg/tests/golden.rs` reads. Those tests run offline in `cargo test --workspace --locked`.

This tool is outside the Cargo workspace, because the workspace must not depend on the SDK. It pins the SDK to commit `660268e4`.

## Regenerate the fixtures

Regenerate them when you bump the SDK pin, when 0G changes its tree, or when you add a sample size to `CASES` in `src/main.rs`.

You need `protoc`, because the SDK's libp2p dependency compiles `.proto` files at build time. On macOS, run `brew install protobuf`.

From the repo root, run:

```sh
cargo run --release --locked --manifest-path tools/zg-golden/Cargo.toml > crates/zg/tests/fixtures/merkle.json
cargo test -p slashfs-zg --locked
```

Keep `--locked`. The SDK depends on a yanked crate (`core2`) that Cargo resolves only because `Cargo.lock` pins it.

If the tests fail after you regenerate, `slashfs-zg` no longer matches 0G. Fix the crate. Don't edit the fixtures by hand.

The sample bytes come from SplitMix64: byte `i` is the low byte of SplitMix64(`i`). `golden.rs` generates the same bytes, so if you change the sample in one place, change it in the other too. Each case records its first 16 sample bytes as `sample_head`, so if the two copies drift apart, the test `every_fixture_hashed_the_same_sample_bytes` fails.
