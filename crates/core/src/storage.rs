//! The boundary between the engine and 0G Storage (SPEC §4.1).
//!
//! The engine never talks to 0G directly. It commits Packs and reads byte ranges from
//! them through the [`Storage`] trait. The real implementation wraps the 0G Rust SDK and
//! the storage-node segment RPC; the [`fake`] implementation keeps Packs in RAM so the
//! engine's tests run without the network (an issue #5 acceptance criterion).
//!
//! Reads are expressed as byte ranges within a Pack. Because 0G serves data in 256 KiB
//! segments built from 256-byte sectors (SPEC §7), a range is planned into the segments
//! that cover it (see [`plan_segments`]) so a read fetches only the covering segments,
//! never the whole Pack (SPEC §5.4).

use crate::error::Result;
use crate::pack::Pack;

/// Bytes per 0G flow entry (sector): 256 bytes (SPEC §7).
pub const SECTOR_SIZE: u64 = 256;
/// Sectors per 256 KiB segment (SPEC §7).
pub const SECTORS_PER_SEGMENT: u64 = 1024;
/// Bytes per 0G segment: 256 KiB (SPEC §7).
pub const SEGMENT_SIZE: u64 = SECTOR_SIZE * SECTORS_PER_SEGMENT;

/// Where a Pack landed on 0G: the Flow transaction sequence number that names it.
///
/// A Manifest reference locates data by this sequence number plus an offset and length
/// within the Pack (SPEC §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TxSeq(pub u64);

/// One storage-node segment request covering part of a byte range (SPEC §5.4).
///
/// `skip`/`take` carve the requested bytes out of the segment-aligned response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentRequest {
    /// The Pack-local segment index to fetch.
    pub segment: u64,
    /// Bytes to drop from the front of the segment.
    pub skip: u64,
    /// Bytes to keep after `skip`.
    pub take: u64,
}

/// Maps the byte range `[offset, offset + length)` within a Pack to the segment
/// requests that cover it, split so no request crosses a 256 KiB segment boundary
/// (each segment is served by its own storage-node RPC, SPEC §5.4).
#[must_use]
pub fn plan_segments(offset: u64, length: u64) -> Vec<SegmentRequest> {
    let mut reqs = Vec::new();
    let end = offset + length;
    let mut pos = offset;
    while pos < end {
        let segment = pos / SEGMENT_SIZE;
        let segment_end = (segment + 1) * SEGMENT_SIZE;
        let piece_end = end.min(segment_end);
        reqs.push(SegmentRequest {
            segment,
            skip: pos - segment * SEGMENT_SIZE,
            take: piece_end - pos,
        });
        pos = piece_end;
    }
    reqs
}

/// The 0G Storage backend the engine commits Packs to and reads ranges from.
///
/// It is synchronous and object-safe so the engine stays simple and can be mocked; the
/// real 0G adapter bridges to the async SDK internally.
///
/// A Commit is two steps so Manifest nodes can embed the absolute location of the Packs
/// they reference (SPEC §5.3). The engine first [`reserve`](Storage::reserve)s the
/// `pack_count` consecutive transaction sequence numbers the Commit will occupy, seals
/// its nodes against those numbers, then [`commit`](Storage::commit)s the finished Packs
/// at the reserved base. Because the engine's node encoding is fixed-width in the
/// reference fields, it can size the Packs up front with placeholder references and know
/// `pack_count` before it reserves.
pub trait Storage {
    /// Reserves `pack_count` consecutive transaction sequence numbers and returns the
    /// base (the sequence number of the first Pack). Pack `i` of the Commit will be at
    /// `base + i`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](crate::error::Error::Storage) if numbers cannot be
    /// reserved.
    fn reserve(&self, pack_count: usize) -> Result<TxSeq>;

    /// Commits a Drive's Packs in one 0G transaction at the reserved `base`.
    ///
    /// Several Packs in one Commit are submitted together with `batchSubmit` (SPEC §5.2,
    /// ADR-0004). Each Pack carries the `drive_id` as its 0G tag so a lost Head can be
    /// rebuilt from the chain (SPEC §5.3). The returned sequence numbers line up with
    /// `packs` in order and start at `base`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](crate::error::Error::Storage) if the submission or
    /// upload fails.
    fn commit(&self, drive_id: &[u8; 32], base: TxSeq, packs: &[Pack]) -> Result<Vec<TxSeq>>;

    /// Reads the byte range `[offset, offset + length)` from the Pack named by `tx_seq`.
    ///
    /// The real backend fetches only the covering 256 KiB segments (SPEC §5.4). The
    /// returned buffer is exactly `length` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`](crate::error::Error::Storage) if the Pack is unknown or
    /// a segment cannot be fetched.
    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> Result<Vec<u8>>;
}

pub mod fake;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_inside_one_segment_is_a_single_request() {
        let reqs = plan_segments(100, 200);
        assert_eq!(
            reqs,
            vec![SegmentRequest {
                segment: 0,
                skip: 100,
                take: 200
            }]
        );
    }

    #[test]
    fn a_range_spanning_a_boundary_splits_into_two_requests() {
        // Start 100 bytes before the first boundary, run 300 bytes past it.
        let offset = SEGMENT_SIZE - 100;
        let reqs = plan_segments(offset, 400);
        assert_eq!(
            reqs,
            vec![
                SegmentRequest {
                    segment: 0,
                    skip: SEGMENT_SIZE - 100,
                    take: 100,
                },
                SegmentRequest {
                    segment: 1,
                    skip: 0,
                    take: 300,
                },
            ]
        );
    }

    #[test]
    fn requested_bytes_equal_the_range_length() {
        let reqs = plan_segments(123, 5 * SEGMENT_SIZE + 7);
        let total: u64 = reqs.iter().map(|r| r.take).sum();
        assert_eq!(total, 5 * SEGMENT_SIZE + 7);
    }
}
