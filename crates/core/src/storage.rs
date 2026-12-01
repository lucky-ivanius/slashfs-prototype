use crate::error::Result;
use crate::pack::Pack;

pub const SECTOR_SIZE: u64 = 256;
pub const SECTORS_PER_SEGMENT: u64 = 1024;
pub const SEGMENT_SIZE: u64 = SECTOR_SIZE * SECTORS_PER_SEGMENT;

/// The Flow transaction sequence number that names a Pack on 0G
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct TxSeq(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentRequest {
    pub segment: u64,
    pub skip: u64,
    pub take: u64,
}

/// Splits a byte range of a Pack into requests that each stay inside one 256 KiB segment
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

/// The 0G backend the engine commits Packs to and reads ranges from. Its calls block
pub trait Storage {
    /// Submits a Drive's Packs in one 0G transaction tagged with `drive_id`, and returns once each
    /// Pack can be read back. The sequence numbers are consecutive, in `packs` order
    fn commit(&self, drive_id: &[u8; 32], packs: &[Pack]) -> Result<Vec<TxSeq>>;

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> Result<Vec<u8>>;
}

pub mod fake;
pub mod zero_g;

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
