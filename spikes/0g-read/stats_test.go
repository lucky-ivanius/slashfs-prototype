package main

import (
	"testing"
	"time"
)

func millis(v ...int) []time.Duration {
	out := make([]time.Duration, len(v))
	for i, x := range v {
		out[i] = time.Duration(x) * time.Millisecond
	}
	return out
}

func TestSummariseUsesNearestRankPercentiles(t *testing.T) {
	// 20 samples, unsorted: 10, 20, ..., 200 ms.
	samples := millis(200, 10, 190, 20, 180, 30, 170, 40, 160, 50, 150, 60, 140, 70, 130, 80, 120, 90, 110, 100)
	s := Summarise(samples)
	// Nearest rank: p50 -> ceil(0.50*20) = 10th = 100 ms; p95 -> ceil(0.95*20) = 19th = 190 ms.
	if s.P50 != 100*time.Millisecond || s.P95 != 190*time.Millisecond {
		t.Fatalf("got p50=%v p95=%v, want 100ms and 190ms", s.P50, s.P95)
	}
	if s.N != 20 || s.Min != 10*time.Millisecond || s.Max != 200*time.Millisecond {
		t.Fatalf("got n=%d min=%v max=%v", s.N, s.Min, s.Max)
	}
}

func TestMBPerSecondUsesDecimalMegabytes(t *testing.T) {
	// 64 MiB in 4 s = 67_108_864 / 4 / 1e6 = 16.777216 MB/s.
	got := MBPerSecond(64<<20, 4*time.Second)
	if got < 16.7772 || got > 16.7773 {
		t.Fatalf("got %v MB/s, want 16.7772", got)
	}
}
