package main

import (
	"reflect"
	"testing"
)

// A 64 MiB Pack whose first entry sits on a segment boundary (entry 2048 = segment 2).
var alignedPack = FileTx{StartEntryIndex: 2048, Size: 64 << 20}

func TestPlanRangeInsideOneSegment(t *testing.T) {
	got, err := PlanRange(alignedPack, 1000, 300)
	if err != nil {
		t.Fatal(err)
	}
	// Bytes 1000..1300 live in entries 3..5 (768..1536); skip 232 bytes into entry 3.
	want := []SegmentRequest{{GlobalSegment: 2, StartEntry: 3, EndEntry: 6, Skip: 232, Take: 300}}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %+v, want %+v", got, want)
	}
}

func TestPlanRangeSplitsAtGlobalSegmentBoundaries(t *testing.T) {
	// File starts 512 entries into global segment 10, so its local segments
	// straddle global ones: global segment 11 begins at local entry 512.
	tx := FileTx{StartEntryIndex: 10*1024 + 512, Size: 8 << 20}
	// A 1 MiB Chunk at byte 100_000 (entry 390, 160 bytes in).
	got, err := PlanRange(tx, 100_000, 1<<20)
	if err != nil {
		t.Fatal(err)
	}
	// Range end = 1_148_576 bytes = entry 4486, 160 bytes in -> last entry 4487 exclusive.
	want := []SegmentRequest{
		{GlobalSegment: 10, StartEntry: 390, EndEntry: 512, Skip: 160, Take: 31_072},
		{GlobalSegment: 11, StartEntry: 512, EndEntry: 1536, Skip: 0, Take: 262_144},
		{GlobalSegment: 12, StartEntry: 1536, EndEntry: 2560, Skip: 0, Take: 262_144},
		{GlobalSegment: 13, StartEntry: 2560, EndEntry: 3584, Skip: 0, Take: 262_144},
		{GlobalSegment: 14, StartEntry: 3584, EndEntry: 4487, Skip: 0, Take: 231_072},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("got %+v\nwant %+v", got, want)
	}
}

func TestPlanRangeRejectsRangePastEndOfFile(t *testing.T) {
	if _, err := PlanRange(FileTx{Size: 1000}, 900, 101); err == nil {
		t.Fatal("expected an error for a range past the end of the file")
	}
}
