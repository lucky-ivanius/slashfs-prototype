# 0G Storage V2 on Galileo: what exists and what it costs

Researched 2026-11-21. Only testnet (Galileo, chain ID 16602) exists. Sources: the npm package
`@0glabs/0g-storage-v2-ts-sdk@0.1.5`, read through the TypeScript sources embedded in its
sourcemap (README line numbers below refer to that package); read-only calls to
`https://evmrpc-testnet.0g.ai` at block about 66.83M; the relayer's `GET /v1/info`; and
[0gfoundation/0g-drive](https://github.com/0gfoundation/0g-drive).

## Code

- **Closed source.** The V2 node, the layout service and the contracts are not public. The SDK's
  protos name `github.com/0gfoundation/0g-storage-v2`, which returns 404 (a private repo).
- **The client is public.** `@0glabs/0g-storage-v2-ts-sdk` (0.1.2–0.1.5, 2026-11-06 to 11-16,
  MIT). Its README section "From a browser: the relayer's HTTP API" (README:193-482) is the guide
  0G Drive tests against.
- **No documentation.** docs.0g.ai and build.0g.ai don't mention V2.

## What is on chain

None of the three contracts has verified source on chainscan-galileo. Their function names come
from matching bytecode selectors.

- **PaymentVault** `0x8A3366F6E2F44DaDa740Ea725C24F11a180CCEcD`. Holds deposits and debt:
  `depositForUser`, `batchDepositForUsers`, `getUserBalance`, `getUserDebt`, `repay`. No
  user-withdraw selector was found.
- **SettlementGateway** `0x041e…5bcb`. One daily settlement per user, sent by the layout
  service's key `0x8298…0616`.
- **ProviderRegistry** `0x21d6…b111`. 8 active storage providers, all admitted by one admin key
  `0x278f…e16a`.
  - The same admin key can upgrade all three contracts through their beacon proxies.
- **Not on chain:** no per-file data hashes, no storage proofs, and no record of uploads or
  deletes. The chain records only payments and providers.

V1 is different. Every Flow submission records the data's Merkle root on chain, and storage nodes
accept only segments that prove against that root (SPEC §7).

## How data gets in

- **The protocol is off chain.** A central **layout service** (`galileo-storage-v2-layout.0g.ai`,
  gRPC with TLS client certificates) assigns where data goes. The client writes each 1 MiB chunk
  to 5 replicas (README:107, 116).
- **The HTTP relayer is a wrapper over it.** Browsers can't present the client certificate, so
  the relayer exists for them (README:4, 8-11, 116-121). Going direct needs that certificate, and
  how to get one is not documented.
- **Uploads and deletes need the account's EIP-712 signature.** The relayer and the layout service
  can't forge them (README:147). They can refuse service, set the daily charges, and drop data
  with no on-chain penalty. Downloads are checked against the data hash (README:395-398).
- **Storage nodes** expose `Write`, `Read`, `Fill`, `Trim`, `Seal`, `GetMetadata` and
  `GetEntryStates`, and no proof call.

## Prices

| | V2 (testnet) | V1 (same on testnet and mainnet) |
|---|---|---|
| How it's charged | Rent, settled daily: 15 wei per byte per second (3 per replica × 5) | Once per upload: 30,733,644,962 wei per 256-byte sector |
| 0G per GiB-year | 0.508 | 0.129 (pays nodes for 12 months) |
| 0G per TiB-month | 42.75 | about 11.0 |
| Per upload or Commit | none | gas, about 0.002 0G |
| Reads | free reads are rate-limited (2 at a time, 5 MiB/s); hot reads cost 0.01 0G per GiB | free |
| Other | needs 7 days of rent in the balance before an upload; a short balance becomes debt, then uploads are refused (`PAYER_SHORTFALL`, `PAYER_DELINQUENT`) | — |

- **Where the V2 rate comes from.** It was read from settlements of a real account. The 10% fee
  comes out of the providers' share and is not added on top. It matches the SDK README's "about
  38.9 0G per TB per 30-day month" (README:237).
- **Deletion.** When unpaid data is deleted is not documented.

What that means at $0.1126 per 0G:

| Workload | V1 | V2 |
|---|---|---|
| 1 TiB of media, per month | about $1.24 | about $4.81 |
| One busy Agent: 5 GiB, a Commit every 5 s for 2 h a day, per month | about $9.70, nearly all gas | about $0.02 |
| A full 100 GiB quota, per year | about $1.45 (paid at upload) | about $5.72 |
