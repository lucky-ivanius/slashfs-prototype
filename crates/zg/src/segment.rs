//! Segments as storage nodes take them: a segment's bytes with its Merkle proof (SPEC
//! §7).
//!
//! An upload carries only segments that hold file data. Each is cut to whole 256-byte
//! sectors: every segment but the last is a full 256 KiB, and the last ends at the sector
//! that holds the file's last byte, zero-padded. Segments of pure padding past the data
//! are never sent; storage nodes fill them in from the root. This follows the 0G Rust
//! SDK's segment uploader (`transfer/uploader.rs`, `SegmentUploader::do_task`).

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::merkle::{
    Hash, MerkleTree, Proof, SECTOR_SIZE, SECTORS_PER_SEGMENT, SEGMENT_SIZE, padded_sectors,
    sector_root,
};

/// One segment of a file with the proof that it belongs to the file
/// (`zgs_uploadSegments`).
///
/// On the wire it is `{"root": "0x…", "data": "<base64>", "index": n, "proof": {…},
/// "fileSize": n}`, the SDK's and the storage node's `SegmentWithProof`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentWithProof {
    /// The file's Merkle root.
    #[serde(with = "crate::encoding::hash")]
    pub root: Hash,
    /// The segment's bytes, whole sectors: 256 KiB except in the file's last segment.
    #[serde(with = "crate::encoding::base64_bytes")]
    pub data: Vec<u8>,
    /// The segment's index in the file (not in the Flow).
    pub index: usize,
    /// The proof from the segment's root to the file's root.
    pub proof: Proof,
    /// The file's size in bytes, before padding.
    pub file_size: usize,
}

impl SegmentWithProof {
    /// Segment `index` of `file`, whose 0G Merkle tree is `tree`, ready to upload.
    ///
    /// `tree` must be [`MerkleTree::new`] of `file`; with any other tree the segment
    /// carries a proof storage nodes reject.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyData`] if `file` is empty, and
    /// [`Error::SegmentOutOfRange`] if `index` is not below
    /// [`data_segments`]`(file.len())`.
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

    /// Checks the segment the way a storage node does before it accepts it: the data is
    /// the segment's whole sectors, and the proof leads from the root of the data, with
    /// the file's zero padding, to [`root`](Self::root) at position
    /// [`index`](Self::index). The 0G SDK's `padded_segment_root` and
    /// `Proof::validate_hash`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SegmentOutOfRange`] if the file has no data segment `index`, and
    /// [`Error::InvalidSegment`] if the data has the wrong length or the proof does not
    /// check out.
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
        // The node pads the segment with zero sectors up to the file's padded size.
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

/// How many segments of a `file_size`-byte file hold data, and so are uploaded. Padding
/// can add more segments to the Merkle tree ([`MerkleTree::num_segments`]).
#[must_use]
pub fn data_segments(file_size: usize) -> usize {
    file_size.div_ceil(SEGMENT_SIZE)
}

/// The global segments of the Flow that hold a file's data: the file starts at sector
/// `start_entry_index` of the Flow and is `size` bytes long ([`Transaction`]'s fields).
/// Storage nodes shard by these global indexes; subtract `range.start` for the file's
/// own segment index. Empty for an empty file.
///
/// The 0G SDK's `segment_range`, which returns the last segment instead of the end.
///
/// [`Transaction`]: crate::Transaction
#[must_use]
pub fn segment_range(start_entry_index: u64, size: u64) -> Range<u64> {
    let sectors_per_segment = SECTORS_PER_SEGMENT as u64;
    let first = start_entry_index / sectors_per_segment;
    if size == 0 {
        return first..first;
    }
    // Both values come from a storage node, so saturate rather than overflow.
    let last_sector = start_entry_index.saturating_add(size.div_ceil(SECTOR_SIZE as u64) - 1);
    first..last_sector / sectors_per_segment + 1
}
