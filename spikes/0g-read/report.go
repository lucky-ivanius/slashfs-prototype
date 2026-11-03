package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"sort"
	"time"
)

// SPEC §9 read targets.
const (
	targetP50 = 500 * time.Millisecond
	targetP95 = 1500 * time.Millisecond
)

func cmdReport(paths []string) error {
	for _, p := range paths {
		b, err := os.ReadFile(p)
		if err != nil {
			return err
		}
		var r Results
		if err := json.Unmarshal(b, &r); err != nil {
			return fmt.Errorf("%s: %w", p, err)
		}
		fmt.Printf("## %s\n\n", p)
		printSummary(os.Stdout, &r)
		fmt.Println()
	}
	return nil
}

func ms(d time.Duration) string { return fmt.Sprintf("%d ms", d.Milliseconds()) }

func pass(ok bool) string {
	if ok {
		return "pass"
	}
	return "MISS"
}

func printSummary(w io.Writer, r *Results) {
	limit := "none"
	if r.LimitMbps > 0 {
		limit = fmt.Sprintf("%.0f Mbps", r.LimitMbps)
	}
	fmt.Fprintf(w, "network %s, vantage %q, rate limit %s, started %s\n\n", r.Network, r.Label, limit, r.StartedAt.Format(time.RFC3339))

	fmt.Fprintf(w, "Indexer: %d trusted + %d discovered nodes; shard layouts %v\n", r.Indexer.Trusted, r.Indexer.Discovered, r.Indexer.ShardLayouts)
	for _, l := range r.Indexer.FileLocations {
		fmt.Fprintf(w, "  txSeq %d: indexer_getFileLocations %s, %d nodes, all shards covered: %v %s\n", l.TxSeq, ms(l.Lookup), len(l.Nodes), l.Covered, l.Error)
	}
	fmt.Fprintln(w, "\n| node | shard | first call (new TCP) | warm call |")
	fmt.Fprintln(w, "| :-- | :-- | --: | --: |")
	for _, n := range r.Nodes {
		if !n.Reachable {
			fmt.Fprintf(w, "| %s | %s | unreachable | |\n", n.URL, n.Shard)
			continue
		}
		fmt.Fprintf(w, "| %s | %s | %s | %s |\n", n.URL, n.Shard, ms(n.ColdCall), ms(n.WarmCall))
	}

	fmt.Fprintln(w, "\nCold random reads (Done = whole Chunk received, the earliest proofs can serve its first byte):")
	fmt.Fprintln(w, "\n| Chunk | reads | Done p50 | Done p95 | max | first segment p50 | slowest segment TTFB p50 | over 4 s | failed | p50 ≤ 500 ms | p95 ≤ 1.5 s |")
	fmt.Fprintln(w, "| --: | --: | --: | --: | --: | --: | --: | --: | --: | :-- | :-- |")
	for _, s := range r.Random {
		fmt.Fprintf(w, "| %d MiB | %d | %s | %s | %s | %s | %s | %d | %d | %s | %s |\n", s.ChunkMiB, s.Done.N,
			ms(s.Done.P50), ms(s.Done.P95), ms(s.Done.Max), ms(s.FirstSeg.P50), ms(s.SegTTFB.P50), s.Over4s, s.Failed,
			pass(s.Done.P50 <= targetP50), pass(s.Done.P95 <= targetP95))
	}

	fmt.Fprintln(w, "\nSequential reads (1 MiB Chunks):")
	fmt.Fprintln(w, "\n| Chunks in flight | MB/s | Mbit/s | wire MB/s | first Chunk | retries | error |")
	fmt.Fprintln(w, "| --: | --: | --: | --: | --: | --: | :-- |")
	for _, s := range r.Seq {
		fmt.Fprintf(w, "| %d | %.2f | %.1f | %.2f | %s | %d | %s |\n", s.Window, s.MBps, s.MBps*8, s.WireMBps, ms(s.FirstChunk), s.Retries, s.Error)
	}

	type kv struct {
		k string
		v int
	}
	var used []kv
	for k, v := range r.NodesUsed {
		used = append(used, kv{k, v})
	}
	sort.Slice(used, func(i, j int) bool { return used[i].v > used[j].v })
	fmt.Fprintf(w, "\nSegments served per node (%d nodes):", len(used))
	for _, u := range used {
		fmt.Fprintf(w, " %s=%d", u.k, u.v)
	}
	fmt.Fprintln(w)
}
