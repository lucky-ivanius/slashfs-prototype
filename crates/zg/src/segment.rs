use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::merkle::{
    Hash, MerkleTree, Proof, SECTOR_SIZE, SECTORS_PER_SEGMENT, SEGMENT_SIZE, padded_sectors,
    sector_root,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentWithProof {
    #[serde(with = "crate::encoding::hash")]
    pub root: Hash,
    #[serde(with = "crate::encoding::base64_bytes")]
    pub data: Vec<u8>,
    /// The segment's index in the file, not in the Flow
    pub index: usize,
    pub proof: Proof,
    pub file_size: usize,
}

impl SegmentWithProof {
    /// `tree` must be [`MerkleTree::new`] of `file`, or storage nodes reject the proof
    pub fn new(file: &[u8], tree: &MerkleTree, index: usize) -> Result<Self> {
        if file.is_empty() {
            return Err(Error::EmptyData);
        }
        let segments = data_segments(file.len());
        if index >= segments {
            return Err(Error::SegmentOutOfRange { index, segments });
        }
        let start = index * SEGMENT_SIZE;
        let end = (start + SEGMENT_SIZE).min(file.len());
        let mut data = file[start..end].to_vec();
        data.resize((end - start).div_ceil(SECTOR_SIZE) * SECTOR_SIZE, 0);
        Ok(Self {
            root: tree.root(),
            data,
            index,
            proof: tree.proof(index)?,
            file_size: file.len(),
        })
    }

    pub fn validate(&self) -> Result<()> {
        let index = self.index;
        let sectors = self.file_size.div_ceil(SECTOR_SIZE);
        let segments = sectors.div_ceil(SECTORS_PER_SEGMENT);
        if index >= segments {
            return Err(Error::SegmentOutOfRange { index, segments });
        }
        let first = index * SECTORS_PER_SEGMENT;
        let data_sectors = (sectors - first).min(SECTORS_PER_SEGMENT);
        if self.data.len() != data_sectors * SECTOR_SIZE {
            return Err(Error::InvalidSegment {
                index,
                reason: "its data is not the segment's whole sectors",
            });
        }
        let padded = padded_sectors(sectors);
        let segment_root = sector_root(&self.data, 0, (padded - first).min(SECTORS_PER_SEGMENT));
        self.proof.validate(
            &self.root,
            &segment_root,
            index,
            padded.div_ceil(SECTORS_PER_SEGMENT),
        )
    }
}

#[must_use]
pub fn data_segments(file_size: usize) -> usize {
    file_size.div_ceil(SEGMENT_SIZE)
}

/// The global Flow segments that hold a file's data. Subtract `range.start` for the file's own
/// segment index
#[must_use]
pub fn segment_range(start_entry_index: u64, size: u64) -> Range<u64> {
    let sectors_per_segment = SECTORS_PER_SEGMENT as u64;
    let first = start_entry_index / sectors_per_segment;
    if size == 0 {
        return first..first;
    }
    let last_sector = start_entry_index.saturating_add(size.div_ceil(SECTOR_SIZE as u64) - 1);
    first..last_sector / sectors_per_segment + 1
}
