# Own minimal 0G client instead of the SDK and ethers

Once the Relayer pays for Packs (#7), the client signs nothing, so it replaces the official Rust SDK with its own small 0G client in a new workspace crate, `crates/zg` (package `proofs-zg`). The crate holds the 0G Merkle tree (Pack root, the submission `nodes`, segment proofs), the shard config, and an async JSON-RPC client for storage nodes and the indexer. It depends on a keccak crate, `serde_json` and `reqwest`, and on no EVM library. The SDK only forces a wallet through `Uploader`, whose constructor takes a signer even when no transaction is sent, and it ties the client to `ethers`, which is deprecated. This takes effect after #7. #5 keeps the SDK and a dev wallet. #7 keeps the SDK for the Merkle tree and storage-node RPC, but drops the wallet and `Uploader`, because the Relayer sends the transaction.

`proofs-zg` deals only in 0G concepts. It takes bytes and returns roots, `nodes` and proofs, and it talks to storage nodes and the indexer. It knows nothing about Packs, Drives, the `Storage` trait or the Relayer. `core` keeps `ZeroGStorage` as the adapter that turns Packs into `zg` calls, and it keeps the Relayer client. Errors use the crate's own `thiserror` type, because it is a library.

## Considered Options

- **Keep the SDK and build `Uploader` with a throwaway key and `skip_tx`**: rejected. It still needs an EVM RPC connection and a fake wallet, and it keeps `ethers`.
- **Keep the SDK but rebuild its segment-upload loop from public parts**: rejected. It removes the wallet but keeps `ethers` and the yanked `core2` pin.
- **Swap `ethers` for `alloy`**: rejected. The client signs nothing after #7, so it needs no EVM library at all.
- **A module inside `crates/core`**: rejected in favour of a separate crate, which keeps 0G's wire format apart from proofs' own concepts and lets it be tested on its own.
- **A blocking client (`ureq` plus threads)**: rejected. The mount runs on Tokio through `nfsserve`, and an async client lets the `Storage` trait become async instead of blocking on a second runtime.

## Consequences

- If our Merkle root differs from 0G's in any padding rule, storage nodes reject every segment. Two checks guard this:
  - **Golden vectors** run in CI on every change. A generator under `tools/`, outside the Cargo workspace, runs the pinned SDK on sample sizes (1 byte, 256 bytes, one segment, one segment plus 1 byte, a multi-segment size that isn't a power of two) and writes the root, `nodes` and a few proofs as fixtures. The fixtures are generated before the SDK is removed, and the generator stays so they can be regenerated if 0G changes its tree.
  - **A Galileo smoke test**, `scripts/galileo-smoke.sh`, does a real upload through the dev Relayer with the developer's own `proofs login` session. It is run by hand, never in CI. (It first ran nightly in CI as a Clerk test account, but Clerk can rotate a refresh token on use, which kept killing the stored Actions secret.)
- The client holds no wallet and no private key, and needs no EVM RPC endpoint.
- The `core2` workaround and the `protoc` build dependency go with the SDK.
- Receipt parsing (`Submit` events) moves to the Relayer, which returns each Pack's sequence number.
