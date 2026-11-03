package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptrace"
	"time"

	"golang.org/x/time/rate"
)

// RPC is a minimal JSON-RPC 2.0 client with keep-alive connections and an
// optional download rate limit shared by all requests (to emulate a slower link).
type RPC struct {
	http    *http.Client
	limiter *rate.Limiter
}

// CallStats records how one call went on the wire.
type CallStats struct {
	TTFB      time.Duration // request start to first response byte
	Total     time.Duration // request start to body fully read
	WireBytes int64         // response body bytes (JSON, base64 payload)
	NewConn   bool          // a new TCP connection was dialled for this call
}

func NewRPC(limitMbps float64) *RPC {
	tr := &http.Transport{
		DialContext:         (&net.Dialer{Timeout: 5 * time.Second, KeepAlive: 30 * time.Second}).DialContext,
		MaxIdleConns:        512,
		MaxIdleConnsPerHost: 64,
		IdleConnTimeout:     120 * time.Second,
		DisableCompression:  true, // storage nodes do not compress; keep byte counts honest
	}
	r := &RPC{http: &http.Client{Transport: tr, Timeout: 60 * time.Second}} // backstop; reads set tighter deadlines
	if limitMbps > 0 {
		bytesPerSec := limitMbps * 1e6 / 8
		r.limiter = rate.NewLimiter(rate.Limit(bytesPerSec), 64<<10)
	}
	return r
}

type rpcResponse struct {
	Result json.RawMessage `json:"result"`
	Error  *struct {
		Code    int    `json:"code"`
		Message string `json:"message"`
	} `json:"error"`
}

// Call invokes method on url and decodes the result into out. A JSON null
// result leaves out untouched and returns found=false.
func (r *RPC) Call(ctx context.Context, url, method string, params []any, out any) (stats CallStats, found bool, err error) {
	if params == nil {
		params = []any{}
	}
	body, _ := json.Marshal(map[string]any{"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
	start := time.Now()
	trace := &httptrace.ClientTrace{
		GotConn:              func(info httptrace.GotConnInfo) { stats.NewConn = !info.Reused },
		GotFirstResponseByte: func() { stats.TTFB = time.Since(start) },
	}
	req, err := http.NewRequestWithContext(httptrace.WithClientTrace(ctx, trace), http.MethodPost, url, bytes.NewReader(body))
	if err != nil {
		return stats, false, err
	}
	req.Header.Set("content-type", "application/json")
	resp, err := r.http.Do(req)
	if err != nil {
		return stats, false, err
	}
	defer resp.Body.Close()
	var src io.Reader = resp.Body
	if r.limiter != nil {
		src = &limitedReader{ctx: ctx, r: resp.Body, l: r.limiter}
	}
	raw, err := io.ReadAll(src)
	stats.Total = time.Since(start)
	stats.WireBytes = int64(len(raw))
	if err != nil {
		return stats, false, err
	}
	if resp.StatusCode != http.StatusOK {
		return stats, false, fmt.Errorf("%s: HTTP %d", method, resp.StatusCode)
	}
	var rr rpcResponse
	if err := json.Unmarshal(raw, &rr); err != nil {
		return stats, false, fmt.Errorf("%s: %w", method, err)
	}
	if rr.Error != nil {
		return stats, false, fmt.Errorf("%s: rpc error %d: %s", method, rr.Error.Code, rr.Error.Message)
	}
	if len(rr.Result) == 0 || string(rr.Result) == "null" {
		return stats, false, nil
	}
	if out != nil {
		if err := json.Unmarshal(rr.Result, out); err != nil {
			return stats, false, fmt.Errorf("%s: decode result: %w", method, err)
		}
	}
	return stats, true, nil
}

type limitedReader struct {
	ctx context.Context
	r   io.Reader
	l   *rate.Limiter
}

func (lr *limitedReader) Read(p []byte) (int, error) {
	if len(p) > lr.l.Burst() {
		p = p[:lr.l.Burst()]
	}
	n, err := lr.r.Read(p)
	if n > 0 {
		if werr := lr.l.WaitN(lr.ctx, n); werr != nil {
			return n, werr
		}
	}
	return n, err
}

// --- 0G RPC shapes ---------------------------------------------------------

type shardedNode struct {
	URL    string `json:"url"`
	Config struct {
		ShardID  uint64 `json:"shardId"`
		NumShard uint64 `json:"numShard"`
	} `json:"config"`
	Latency int64 `json:"latency"`
}

func (n shardedNode) node() Node {
	return Node{URL: n.URL, ShardID: n.Config.ShardID, NumShard: n.Config.NumShard}
}

type shardedNodes struct {
	Trusted    []shardedNode `json:"trusted"`
	Discovered []shardedNode `json:"discovered"`
}

type fileInfo struct {
	Tx struct {
		DataMerkleRoot  string `json:"dataMerkleRoot"`
		StartEntryIndex uint64 `json:"startEntryIndex"`
		Size            uint64 `json:"size"`
		Seq             uint64 `json:"seq"`
	} `json:"tx"`
	Finalized      bool   `json:"finalized"`
	Pruned         bool   `json:"pruned"`
	UploadedSegNum uint64 `json:"uploadedSegNum"`
}
