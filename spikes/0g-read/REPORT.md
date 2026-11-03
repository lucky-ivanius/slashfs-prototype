# Spike: 0G read latency and throughput (issue #2)

Measured 3 November 2026 on Galileo and mainnet, using the SPEC §5.4 read path:
`indexer_getFileLocations`, then 256 KiB segments fetched in parallel from storage nodes with
`zgs_downloadSegmentByTxSeq`. The indexer gateway and Hot Storage were not used.

## Verdict: go, with conditions

At about 100 Mbps and close to the storage nodes, both networks meet the SPEC §9 latency
targets for cold random reads. Sequential reads reach 73–74 Mbit/s. "Open without downloading
first" holds there, so it does not need rethinking. Four conditions follow from the data:

1. **The client must not ask the indexer on every read.** `indexer_getFileLocations` takes
   160–440 ms per call. Adding it to a 4 MiB read puts the p50 at 660–910 ms. The client must
   cache the node list per Pack, or route by shard from `indexer_getShardedNodes` without a
   per-Pack lookup.
2. **Distance to the nodes decides p50.** Every storage node that held our files is in the US.
   From the dev Mac (about 190 ms round trip, about 44 Mbps), p50 misses by 150–720 ms, while p95
   and throughput still pass. Alpha users far from the US will see the slower numbers.
3. **4 MiB Chunks are at the edge of the target at 100 Mbps.** The p50 is 474–493 ms, and nearly
   all of it is transfer time. Segments travel as base64 inside JSON, so the link carries 1.33
   bytes per byte of data.
4. **SPEC §9's throughput target needs fixing.** "≥ 30 MB/s over a 100 Mbps link" is impossible,
   because 100 Mbps is 12.5 MB/s. We judged against 30 Mbit/s instead, as agreed. Suggested
   wording: "≥ 30 Mbit/s, or ≥ 70% of the link".

## Results

"Done" is the time until the whole Chunk has arrived. proofs decrypts a Chunk (AEAD) before it
serves any byte of it, so Done is the time to first byte the app sees. Connections were opened
before the timed reads, as a mounted client would have them. 40 reads per Chunk size (38 for
mainnet 4 MiB from the dev Mac, where 2 reads found no unused segments), nearest-rank
percentiles. Every read was cold: no segment was read twice across all runs.

### Near the nodes, capped at 100 Mbps (GitHub Actions runner, US)

| Network | Chunk | p50 | p95 | max | p50 ≤ 500 ms | p95 ≤ 1.5 s | first read of a Pack, p50 (with indexer lookup) |
| :-- | --: | --: | --: | --: | :-- | :-- | --: |
| mainnet | 1 MiB | 138 ms | 181 ms | 311 ms | pass | pass | 574 ms |
| mainnet | 4 MiB | 474 ms | 485 ms | 493 ms | pass | pass | 910 ms |
| Galileo | 1 MiB | 150 ms | 207 ms | 277 ms | pass | pass | 316 ms |
| Galileo | 4 MiB | 493 ms | 505 ms | 548 ms | pass | pass | 658 ms |

| Network | Chunks in flight | MB/s | Mbit/s | MB/s on the wire | ≥ 30 Mbit/s | ≥ 30 MB/s (SPEC as written) |
| :-- | --: | --: | --: | --: | :-- | :-- |
| mainnet | 5 (1 + read-ahead 4) | 9.26 | 74.1 | 12.35 | pass | miss |
| mainnet | 16 | 9.19 | 73.5 | 12.25 | pass | miss |
| Galileo | 5 | 9.17 | 73.4 | 12.23 | pass | miss |
| Galileo | 16 | 9.02 | 72.2 | 12.03 | pass | miss |

Sequential reads fill the 100 Mbps cap: 12.0–12.35 MB/s on the wire. About 25% of the link goes
to base64 overhead. Raising the number of Chunks in flight from 5 to 16 adds nothing.

### Far from the nodes (dev Mac: about 44 Mbps, about 190 ms round trip)

| Network | Chunk | p50 | p95 | max | p50 ≤ 500 ms | p95 ≤ 1.5 s | sequential (5 in flight) |
| :-- | --: | --: | --: | --: | :-- | :-- | --: |
| mainnet | 1 MiB | 713 ms | 1340 ms | 2395 ms | miss | pass | 38.9 Mbit/s |
| mainnet | 4 MiB | 1219 ms | 1481 ms | 1520 ms | miss | pass | |
| Galileo | 1 MiB | 647 ms | 975 ms | 1019 ms | miss | pass | 39.0 Mbit/s |
| Galileo | 4 MiB | 1082 ms | 1341 ms | 3721 ms | miss | pass | |

No read in any run took longer than the 4 s fetch timeout (SPEC §5.4.7). The slowest was
3721 ms, a Galileo 4 MiB read from the dev Mac.

## How segments are routed, and which nodes served them

- A file's segment `i` is global segment `(startEntryIndex + entry) / 1024`, where an entry is
  256 bytes. A node holds a global segment if `numShard < 2`, or if
  `segment % numShard == shardId`. Every node that held our files uses `numShard = 2`, so even
  segments live on shard 0 and odd ones on shard 1. A 1 MiB Chunk at an arbitrary offset spans 5
  segments, and a 4 MiB Chunk spans 17. Both are always split across the 2 shards, one call per
  segment, all in parallel.
- A node that does not hold a segment returns `null`, not an error.
- **Mainnet:** the indexer lists 18 nodes: 4 trusted and 14 discovered. Their layouts are 0/1 ×3,
  0/2 ×6, 1/2 ×8 and 1/4 ×1. `indexer_getFileLocations` returned 2 trusted nodes per file, one per
  shard. 3 nodes served all reads: `34.169.236.186` (shard 1, the only one for odd segments), plus
  `34.66.131.173` and `34.71.110.60` (shard 0).
- **Galileo:** 6 trusted nodes (3 per shard) and none discovered. 2 nodes per file. 3 nodes
  served reads: `34.169.28.106` (shard 1), plus `34.83.53.209` and `34.19.125.196` (shard 0).
- **Redundancy:** every file was held by only one node per shard, so no failover happened (0
  retries). With `ExpectedReplica = 1` the uploader writes to one node per shard, and other nodes
  had not picked the files up after a few minutes. Before the alpha, check whether
  `ExpectedReplica ≥ 2` on Pack upload gives two nodes per shard.

## Other findings

- The first response byte of a segment call arrives about one round trip plus a few tens of ms
  after the request. The slowest segment in each read had a median of 41–56 ms from the US runner
  and 203–257 ms from the dev Mac. Opening a new TCP connection costs one more round trip,
  so the client should keep connections to nodes open.
- Storage-node RPC is plain HTTP on port 5678. AEAD protects the content, but anyone on the path
  can see which Pack ranges a user reads. This belongs in SPEC §8's honesty notes.
- Upload of a 64 MiB file took 18–43 s, including the transaction, segment upload and
  finalisation. The cost was 0.009 0G per file on mainnet (storage fee 0.00806 0G plus gas).

## Limits of this measurement

- The 100 Mbps cap is a token bucket in the reader on fast US runners, about 25–50 ms from the
  nodes. It shows the throughput limit of a 100 Mbps link but not the queueing or packet loss of a
  real home connection.
- One day, reads issued one at a time, no other load. With n = 40, p95 is the 38th sample.
- Node-side caching is unknown. Each segment was read only once to keep reads cold.

## Reproduce

```sh
cd spikes/0g-read
go test ./...                      # range→segment planning, shard routing, percentiles
go build -o 0g-read .
./0g-read upload -network galileo -key-file ~/.config/proofs-spike/key -random 8 -seq 2
./0g-read bench  -uploads uploads-galileo.json -part 0/2 -sizes-mib 4,1 -random-per-size 40 -out results/x.json
./0g-read report results/*.json
```

`-part k/n` gives each vantage point its own slice of the data, so reads stay cold. The runner
side is `.github/workflows/spike-0g-read.yml`. Edit `ci-run.json` and push to run it, and delete it
along with this spike. Raw data is in `results/` and `uploads-*.json`. Total spend: 0.090 0G on
mainnet and 0.089 0G of test tokens on Galileo.
