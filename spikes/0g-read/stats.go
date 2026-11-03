package main

import (
	"math"
	"slices"
	"time"
)

// Summary is a nearest-rank latency summary.
type Summary struct {
	N             int
	Min, P50, P95 time.Duration
	Max           time.Duration
}

// Summarise returns nearest-rank percentiles of the samples.
func Summarise(samples []time.Duration) Summary {
	if len(samples) == 0 {
		return Summary{}
	}
	s := slices.Clone(samples)
	slices.Sort(s)
	rank := func(p float64) time.Duration {
		return s[int(math.Ceil(p*float64(len(s))))-1]
	}
	return Summary{N: len(s), Min: s[0], P50: rank(0.50), P95: rank(0.95), Max: s[len(s)-1]}
}

// MBPerSecond is throughput in decimal megabytes (1e6 bytes) per second.
func MBPerSecond(bytes uint64, elapsed time.Duration) float64 {
	return float64(bytes) / elapsed.Seconds() / 1e6
}
