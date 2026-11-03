package main

import "fmt"

const (
	EntrySize       = 256  // bytes per 0G flow entry (sector)
	EntriesPerSeg   = 1024 // entries per 256 KiB segment
	SegmentByteSize = EntrySize * EntriesPerSeg
)

// FileTx is the part of a 0G file's on-chain transaction that read planning needs.
type FileTx struct {
	StartEntryIndex uint64 // first entry of the file in the global flow
	Size            uint64 // file size in bytes
}

// SegmentRequest is one zgs_downloadSegmentByTxSeq call: file-local entries
// [StartEntry, EndEntry), all within GlobalSegment, plus which bytes of the
// response belong to the requested range.
type SegmentRequest struct {
	GlobalSegment uint64
	StartEntry    uint64
	EndEntry      uint64
	Skip          uint64 // bytes to drop from the start of the response
	Take          uint64 // bytes to keep after Skip
}

// PlanRange maps the byte range [offset, offset+length) of a file to the
// segment requests that cover it, split so no request crosses a global
// segment boundary (each global segment lives on its own shard).
func PlanRange(tx FileTx, offset, length uint64) ([]SegmentRequest, error) {
	if length == 0 || offset+length > tx.Size {
		return nil, fmt.Errorf("range [%d, %d) outside file of %d bytes", offset, offset+length, tx.Size)
	}
	var reqs []SegmentRequest
	pos, end := offset, offset+length
	for pos < end {
		entry := pos / EntrySize
		global := (tx.StartEntryIndex + entry) / EntriesPerSeg
		segEndEntry := (global+1)*EntriesPerSeg - tx.StartEntryIndex // file-local entry where the next global segment starts
		pieceEnd := min(end, segEndEntry*EntrySize)
		endEntry := (pieceEnd + EntrySize - 1) / EntrySize
		reqs = append(reqs, SegmentRequest{
			GlobalSegment: global,
			StartEntry:    entry,
			EndEntry:      endEntry,
			Skip:          pos - entry*EntrySize,
			Take:          pieceEnd - pos,
		})
		pos = pieceEnd
	}
	return reqs, nil
}
