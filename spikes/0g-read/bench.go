package main

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"maps"
	"math/rand/v2"
	"os"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// cmdBench measures the SPEC §5.4 read path against files written by `upload`:
// indexer lookup, then 256 KiB segments fetched in parallel from storage nodes
// with zgs_downloadSegmentByTxSeq.
func cmdBench(args []string) error {
	fs := flag.NewFlagSet("bench", flag.ExitOnError)
	uploadsPath := fs.String("uploads", "", "uploads JSON written by `upload`")
	perSize := fs.Int("random-per-size", 40, "cold random reads per Chunk size")
	sizesFlag := fs.String("sizes-mib", "1,4", "Chunk sizes for random reads, in MiB (FastCDC average 1, max 4)")
	windowsFlag := fs.String("seq-windows", "5,16", "Chunks in flight for sequential reads, one per seq file (5 = 1 + read-ahead of 4)")
	limitMbps := fs.Float64("limit-mbps", 0, "cap download rate to emulate a slower link (0 = off)")
	label := fs.String("label", "", "free-text label for this vantage point")
	partFlag := fs.String("part", "0/1", "k/n: use only part k of n of the data, so runs from different vantage points stay cold")
	exclude := fs.String("exclude", "", "comma-separated earlier results JSON files whose random-read segments must not be reused")
	out := fs.String("out", "", "results JSON to write")
	fs.Parse(args)

	up, err := readUploads(*uploadsPath)
	if err != nil {
		return err
	}
	nw, err := lookupNetwork(up.Network)
	if err != nil {
		return err
	}
	sizes, err := parseList(*sizesFlag)
	if err != nil {
		return err
	}
	windows, err := parseList(*windowsFlag)
	if err != nil {
		return err
	}
	if *out == "" {
		*out = fmt.Sprintf("results-%s-%s.json", nw.Name, time.Now().UTC().Format("20060102T150405Z"))
	}

	var part, parts int
	if _, err := fmt.Sscanf(*partFlag, "%d/%d", &part, &parts); err != nil || parts < 1 || part < 0 || part >= parts {
		return fmt.Errorf("bad -part %q", *partFlag)
	}

	b := &bench{rpc: NewRPC(*limitMbps), up: up, nw: nw, part: part, parts: parts, warmSegs: map[[2]uint64]bool{}}
	if *exclude != "" {
		for _, p := range strings.Split(*exclude, ",") {
			if err := b.markWarm(p); err != nil {
				return err
			}
		}
	}
	res := &Results{Network: nw.Name, Label: *label, Part: *partFlag, TracksConns: true, LimitMbps: *limitMbps, StartedAt: time.Now().UTC(), FetchTimeout: chunkTimeout.String()}
	ctx := context.Background()

	if err := b.discover(ctx, res); err != nil {
		return err
	}
	b.warm(ctx, res)
	b.randomReads(ctx, res, sizes, *perSize)
	b.sequentialReads(ctx, res, windows)
	res.NodesUsed = b.nodesUsed()

	if err := writeJSON(*out, res); err != nil {
		return err
	}
	printSummary(os.Stdout, res)
	fmt.Printf("\nwrote %s\n", *out)
	return nil
}

const (
	chunkTimeout = 4 * time.Second  // SPEC §5.4.7: past this a read returns EIO
	hardTimeout  = 20 * time.Second // keep waiting this long to learn how slow a miss really is
)

type bench struct {
	rpc         *RPC
	up          UploadsFile
	nw          Network
	part, parts int                      // random reads use slice part of each file; sequential reads use every parts-th seq file
	warmSegs    map[[2]uint64]bool       // (file index, global segment) already read by an earlier run
	nodes       map[string][]Node        // file root -> nodes holding it
	rtt         map[string]time.Duration // node URL -> warm round trip of a tiny call

	mu   sync.Mutex
	used map[string]int // node URL -> segments served
}

// --- results --------------------------------------------------------------

type Results struct {
	Network      string    `json:"network"`
	Label        string    `json:"label"`
	Part         string    `json:"part"`
	TracksConns  bool      `json:"tracksConns"` // false in results written before NewConns was recorded
	LimitMbps    float64   `json:"limitMbps"`
	StartedAt    time.Time `json:"startedAt"`
	FetchTimeout string    `json:"fetchTimeout"`

	Indexer struct {
		Trusted, Discovered int
		ShardLayouts        map[string]int // "shardId/numShard" -> trusted+discovered nodes
		FileLocations       []FileLocation
	} `json:"indexer"`
	Nodes     []NodeProbe     `json:"nodes"`
	Random    []RandomSummary `json:"random"`
	Seq       []SeqResult     `json:"sequential"`
	NodesUsed map[string]int  `json:"nodesUsed"`
}

type FileLocation struct {
	Root    string
	TxSeq   uint64
	Lookup  time.Duration
	Nodes   []string // "url shardId/numShard"
	Covered bool     // every shard has at least one node
	Error   string   `json:",omitempty"`
}

type NodeProbe struct {
	URL       string
	Shard     string
	ColdCall  time.Duration // first call, including TCP connect
	WarmCall  time.Duration // best of the following calls on a reused connection
	Reachable bool
}

type RandomRead struct {
	File        string
	Offset      uint64
	Length      uint64
	Segments    int
	FirstSeg    time.Duration // first segment fully received
	Done        time.Duration // whole Chunk received and verified: the earliest proofs can serve byte 0 (AEAD)
	SegTTFB     time.Duration // slowest segment's time to first response byte
	Nodes       int
	Retries     int
	NewConns    int // segment calls that had to dial a new TCP connection
	WireBytes   int64
	OverTimeout bool
	Error       string `json:",omitempty"`
}

type RandomSummary struct {
	ChunkMiB uint64
	Reads    []RandomRead
	Done     Summary
	FirstSeg Summary
	SegTTFB  Summary
	Failed   int
	Over4s   int
}

type SeqResult struct {
	File       string
	Window     int
	Bytes      uint64
	Elapsed    time.Duration
	MBps       float64
	WireMBps   float64
	FirstChunk time.Duration
	Retries    int
	Error      string `json:",omitempty"`
}

// --- discovery --------------------------------------------------------------

func (b *bench) discover(ctx context.Context, res *Results) error {
	var sn shardedNodes
	if _, _, err := b.rpc.Call(ctx, b.nw.Indexer, "indexer_getShardedNodes", nil, &sn); err != nil {
		return err
	}
	res.Indexer.Trusted, res.Indexer.Discovered = len(sn.Trusted), len(sn.Discovered)
	res.Indexer.ShardLayouts = map[string]int{}
	for _, n := range append(slices.Clone(sn.Trusted), sn.Discovered...) {
		res.Indexer.ShardLayouts[fmt.Sprintf("%d/%d", n.Config.ShardID, n.Config.NumShard)]++
	}

	b.nodes = map[string][]Node{}
	for _, f := range b.up.Files {
		loc := FileLocation{Root: f.Root, TxSeq: f.TxSeq}
		var found []shardedNode
		start := time.Now()
		_, _, err := b.rpc.Call(ctx, b.nw.Indexer, "indexer_getFileLocations", []any{f.Root}, &found)
		loc.Lookup = time.Since(start)
		if err != nil {
			loc.Error = err.Error()
		}
		var nodes []Node
		for _, n := range found {
			nodes = append(nodes, n.node())
			loc.Nodes = append(loc.Nodes, fmt.Sprintf("%s %d/%d", n.URL, n.Config.ShardID, n.Config.NumShard))
		}
		loc.Covered = covers(nodes)
		if !loc.Covered { // fall back to every other trusted node that reports the file finalized
			for _, n := range sn.Trusted {
				if slices.ContainsFunc(nodes, func(have Node) bool { return have.URL == n.URL }) {
					continue
				}
				var fi fileInfo
				if _, ok, err := b.rpc.Call(ctx, n.URL, "zgs_getFileInfoByTxSeq", []any{f.TxSeq}, &fi); err == nil && ok && fi.Finalized {
					nodes = append(nodes, n.node())
				}
			}
		}
		b.nodes[f.Root] = nodes
		res.Indexer.FileLocations = append(res.Indexer.FileLocations, loc)
	}
	return nil
}

// covers reports whether the nodes together hold every segment.
func covers(nodes []Node) bool {
	if len(nodes) == 0 {
		return false
	}
	maxShard := uint64(1)
	for _, n := range nodes {
		maxShard = max(maxShard, n.NumShard)
	}
	for seg := range maxShard {
		if len(NodesForSegment(nodes, seg)) == 0 {
			return false
		}
	}
	return true
}

// warm opens a keep-alive connection to every node and measures its round
// trip, as a long-running client would have done before the first read.
func (b *bench) warm(ctx context.Context, res *Results) {
	b.rtt = map[string]time.Duration{}
	b.used = map[string]int{}
	seen := map[string]Node{}
	for _, ns := range b.nodes {
		for _, n := range ns {
			seen[n.URL] = n
		}
	}
	for url, n := range seen {
		p := NodeProbe{URL: url, Shard: fmt.Sprintf("%d/%d", n.ShardID, n.NumShard)}
		for i := range 4 {
			cctx, cancel := context.WithTimeout(ctx, 5*time.Second)
			st, _, err := b.rpc.Call(cctx, url, "zgs_getStatus", nil, nil)
			cancel()
			if err != nil {
				break
			}
			if i == 0 {
				p.ColdCall = st.Total
			} else if p.WarmCall == 0 || st.Total < p.WarmCall {
				p.WarmCall = st.Total
			}
		}
		p.Reachable = p.WarmCall > 0 // answered on a reused connection at least once
		if p.Reachable {
			b.rtt[url] = p.WarmCall
			b.openConns(ctx, url, warmConnsPerNode)
		}
		res.Nodes = append(res.Nodes, p)
	}
	sort.Slice(res.Nodes, func(i, j int) bool { return res.Nodes[i].WarmCall < res.Nodes[j].WarmCall })
	for root, ns := range b.nodes { // reachable nodes only, fastest first
		ns = slices.DeleteFunc(ns, func(n Node) bool { _, ok := b.rtt[n.URL]; return !ok })
		sort.SliceStable(ns, func(i, j int) bool { return b.rtt[ns[i].URL] < b.rtt[ns[j].URL] })
		b.nodes[root] = ns
	}
}

// warmConnsPerNode covers the parallel segment calls one 4 MiB Chunk makes to
// a node of a 2-shard layout (17 segments, about 9 per node).
const warmConnsPerNode = 9

// openConns makes n concurrent calls so n keep-alive connections sit idle in the pool.
func (b *bench) openConns(ctx context.Context, url string, n int) {
	var wg sync.WaitGroup
	for range n {
		wg.Add(1)
		go func() {
			defer wg.Done()
			cctx, cancel := context.WithTimeout(ctx, 5*time.Second)
			defer cancel()
			b.rpc.Call(cctx, url, "zgs_getStatus", nil, nil)
		}()
	}
	wg.Wait()
}

// --- reading ------------------------------------------------------------------

type segResult struct {
	data    []byte
	node    string
	stats   CallStats
	retries int
	err     error
}

// fetchSegment tries the nodes holding the segment, fastest first.
func (b *bench) fetchSegment(ctx context.Context, f UploadedFile, req SegmentRequest) segResult {
	var r segResult
	cands := NodesForSegment(b.nodes[f.Root], req.GlobalSegment)
	if len(cands) == 0 {
		r.err = fmt.Errorf("no reachable node holds global segment %d", req.GlobalSegment)
		return r
	}
	for i, n := range cands {
		var b64 string
		st, ok, err := b.rpc.Call(ctx, n.URL, "zgs_downloadSegmentByTxSeq", []any{f.TxSeq, req.StartEntry, req.EndEntry}, &b64)
		r.stats.WireBytes += st.WireBytes
		if err == nil && ok {
			data, derr := base64.StdEncoding.DecodeString(b64)
			if derr == nil && uint64(len(data)) >= req.Skip+req.Take {
				r.data, r.node, r.retries = data[req.Skip:req.Skip+req.Take], n.URL, i
				r.stats.TTFB, r.stats.Total, r.stats.NewConn = st.TTFB, st.Total, st.NewConn
				b.mu.Lock()
				b.used[n.URL]++
				b.mu.Unlock()
				return r
			}
			if derr != nil {
				err = fmt.Errorf("decode segment: %w", derr)
			} else {
				err = fmt.Errorf("short segment: %d bytes", len(data))
			}
		}
		if err == nil {
			err = errors.New("node returned null")
		}
		r.err = fmt.Errorf("%s: %w", n.URL, err)
		r.retries = i + 1
		if ctx.Err() != nil {
			break
		}
	}
	return r
}

// readRange fetches all segments of a byte range in parallel and assembles it.
func (b *bench) readRange(ctx context.Context, f UploadedFile, offset, length uint64) ([]byte, RandomRead) {
	rr := RandomRead{File: f.Root, Offset: offset, Length: length}
	reqs, err := PlanRange(f.Tx(), offset, length)
	if err != nil {
		rr.Error = err.Error()
		return nil, rr
	}
	rr.Segments = len(reqs)
	start := time.Now()
	results := make([]segResult, len(reqs))
	var once sync.Once
	var wg sync.WaitGroup
	for i, req := range reqs {
		wg.Add(1)
		go func() {
			defer wg.Done()
			results[i] = b.fetchSegment(ctx, f, req)
			if results[i].err == nil {
				once.Do(func() { rr.FirstSeg = time.Since(start) })
			}
		}()
	}
	wg.Wait()
	rr.Done = time.Since(start)

	buf := make([]byte, 0, length)
	nodes := map[string]bool{}
	for _, r := range results {
		rr.WireBytes += r.stats.WireBytes
		rr.Retries += r.retries
		rr.SegTTFB = max(rr.SegTTFB, r.stats.TTFB)
		if r.stats.NewConn {
			rr.NewConns++
		}
		if r.err != nil {
			if rr.Error == "" {
				rr.Error = r.err.Error()
			}
			continue
		}
		nodes[r.node] = true
		buf = append(buf, r.data...)
	}
	rr.Nodes = len(nodes)
	if rr.Error != "" {
		return nil, rr
	}
	return buf, rr
}

func (b *bench) randomReads(ctx context.Context, res *Results, sizesMiB []int, perSize int) {
	var files []int
	for i, f := range b.up.Files {
		if f.Role == "random" {
			files = append(files, i)
		}
	}
	if len(files) == 0 {
		return
	}
	content := map[int][]byte{}
	for _, i := range files {
		content[i] = Content(b.up.Files[i].Seed, b.up.Files[i].Size)
	}

	// Plan every read up front so no two reads touch the same segment: each read is cold.
	type plan struct {
		file          int
		offset, size  uint64
		summaryBucket int
	}
	used := maps.Clone(b.warmSegs) // (file, global segment)
	var plans []plan
	for bi, mib := range sizesMiB {
		size := uint64(mib) << 20
		for range perSize {
			for try := 0; try < 5000; try++ {
				fi := files[rand.IntN(len(files))]
				f := b.up.Files[fi]
				lo := f.Size / uint64(b.parts) * uint64(b.part)
				hi := f.Size / uint64(b.parts) * uint64(b.part+1)
				if hi-lo < size {
					break
				}
				off := lo + rand.Uint64N(hi-lo-size+1)
				reqs, err := PlanRange(f.Tx(), off, size)
				free := err == nil
				for _, r := range reqs {
					if used[[2]uint64{uint64(fi), r.GlobalSegment}] {
						free = false
						break
					}
				}
				if !free {
					continue
				}
				for _, r := range reqs {
					used[[2]uint64{uint64(fi), r.GlobalSegment}] = true
				}
				plans = append(plans, plan{fi, off, size, bi})
				break
			}
		}
	}
	rand.Shuffle(len(plans), func(i, j int) { plans[i], plans[j] = plans[j], plans[i] })

	res.Random = make([]RandomSummary, len(sizesMiB))
	for bi, mib := range sizesMiB {
		res.Random[bi].ChunkMiB = uint64(mib)
	}
	for n, p := range plans {
		f := b.up.Files[p.file]
		cctx, cancel := context.WithTimeout(ctx, hardTimeout)
		got, rr := b.readRange(cctx, f, p.offset, p.size)
		cancel()
		if rr.Error == "" && !bytes.Equal(got, content[p.file][p.offset:p.offset+p.size]) {
			rr.Error = "content mismatch"
		}
		rr.OverTimeout = rr.Done > chunkTimeout || rr.Error != ""
		if rr.Error != "" {
			rr.Done = max(rr.Done, hardTimeout) // count a failed read as the slowest possible
		}
		s := &res.Random[p.summaryBucket]
		s.Reads = append(s.Reads, rr)
		fmt.Fprintf(os.Stderr, "random %d/%d: %d MiB, %d segs, done %v, first seg %v, nodes %d %s\n",
			n+1, len(plans), p.size>>20, rr.Segments, rr.Done.Round(time.Millisecond), rr.FirstSeg.Round(time.Millisecond), rr.Nodes, rr.Error)
	}
	for i := range res.Random {
		s := &res.Random[i]
		var done, first, ttfb []time.Duration
		for _, r := range s.Reads {
			done = append(done, r.Done)
			if r.Error == "" {
				first = append(first, r.FirstSeg)
				ttfb = append(ttfb, r.SegTTFB)
			} else {
				s.Failed++
			}
			if r.OverTimeout {
				s.Over4s++
			}
		}
		s.Done, s.FirstSeg, s.SegTTFB = Summarise(done), Summarise(first), Summarise(ttfb)
	}
}

// sequentialReads streams this vantage point's seq files front to back in
// 1 MiB Chunks with a fixed number of Chunks in flight, as read-ahead would.
// Each file is split into one equal slice per window size, so every slice is cold.
func (b *bench) sequentialReads(ctx context.Context, res *Results, windows []int) {
	si := -1
	for _, f := range b.up.Files {
		if f.Role != "seq" {
			continue
		}
		if si++; si%b.parts != b.part {
			continue
		}
		want := Content(f.Seed, f.Size)
		slice := f.Size / uint64(len(windows))
		for wi, window := range windows {
			from, to := slice*uint64(wi), slice*uint64(wi+1)
			sr := b.stream(ctx, f, from, to, window)
			if sr.Error == "" && !bytes.Equal(sr.data, want[from:to]) {
				sr.Error = "content mismatch"
			}
			sr.data = nil
			res.Seq = append(res.Seq, sr.SeqResult)
			fmt.Fprintf(os.Stderr, "sequential window %d: %.2f MB/s (%.2f MB/s on the wire) %s\n", window, sr.MBps, sr.WireMBps, sr.Error)
		}
	}
}

type streamed struct {
	SeqResult
	data []byte
}

func (b *bench) stream(ctx context.Context, f UploadedFile, from, to uint64, window int) streamed {
	const chunk = 1 << 20
	sr := streamed{SeqResult: SeqResult{File: f.Root, Window: window, Bytes: to - from}, data: make([]byte, to-from)}
	sem := make(chan struct{}, window)
	var wg sync.WaitGroup
	var mu sync.Mutex
	var wire int64
	start := time.Now()
	for off := from; off < to; off += chunk {
		n := min(chunk, to-off)
		sem <- struct{}{}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
			cctx, cancel := context.WithTimeout(ctx, hardTimeout)
			defer cancel()
			data, rr := b.readRange(cctx, f, off, n)
			mu.Lock()
			defer mu.Unlock()
			wire += rr.WireBytes
			sr.Retries += rr.Retries
			if off == from {
				sr.FirstChunk = rr.Done
			}
			if rr.Error != "" && sr.Error == "" {
				sr.Error = fmt.Sprintf("offset %d: %s", off, rr.Error)
			}
			copy(sr.data[off-from:], data)
		}()
	}
	wg.Wait()
	sr.Elapsed = time.Since(start)
	sr.MBps = MBPerSecond(sr.Bytes, sr.Elapsed)
	sr.WireMBps = MBPerSecond(uint64(wire), sr.Elapsed)
	return sr
}

// markWarm records the segments read by the random reads of an earlier run.
func (b *bench) markWarm(path string) error {
	raw, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	var prev Results
	if err := json.Unmarshal(raw, &prev); err != nil {
		return fmt.Errorf("%s: %w", path, err)
	}
	for _, s := range prev.Random {
		for _, r := range s.Reads {
			for fi, f := range b.up.Files {
				if f.Root != r.File {
					continue
				}
				reqs, err := PlanRange(f.Tx(), r.Offset, r.Length)
				if err != nil {
					return fmt.Errorf("%s: %w", path, err)
				}
				for _, q := range reqs {
					b.warmSegs[[2]uint64{uint64(fi), q.GlobalSegment}] = true
				}
			}
		}
	}
	return nil
}

func (b *bench) nodesUsed() map[string]int {
	b.mu.Lock()
	defer b.mu.Unlock()
	return maps.Clone(b.used)
}

func parseList(s string) ([]int, error) {
	var out []int
	for _, p := range strings.Split(s, ",") {
		v, err := strconv.Atoi(strings.TrimSpace(p))
		if err != nil || v <= 0 {
			return nil, fmt.Errorf("bad list item %q", p)
		}
		out = append(out, v)
	}
	return out, nil
}
