# Chunks are uploaded to 0G in Packs, not as one 0G file each

Each flush uploads one Pack (a single 0G file, 64 MiB by default, with power-of-two sizing to avoid 0G's padding). The Manifest locates each Chunk by Pack and offset. On mainnet today, gas per GiB comes to about 0.001 0G with Packs, about 0.20 0G with `batchSubmit` of separate Chunk files, and 0.57–0.92 0G with one transaction per Chunk; the storage fee is 0.129 0G either way. One transaction per flush also means one receipt wait and one 1-second polling loop per flush instead of per Chunk, and it avoids queueing transactions on the sponsor wallet. Reads cost the same either way, because storage nodes serve every file in 256 KiB segments.

## Consequences

- The 0G root of a Pack says nothing about the identity of the Chunks inside it. Deduplication relies on Chunk IDs (ADR-0002).
- A Pack can only be renewed or dropped as a whole. Space from deleted Chunks comes back only when a Pack is rewritten.
