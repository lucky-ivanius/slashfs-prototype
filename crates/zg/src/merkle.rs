//! The 0G Merkle tree of a file (SPEC §7).
//!
//! 0G splits a file into 256-byte sectors and pads it with zero sectors to a multiple of
//! `nextPow2(sectors) / 16` sectors (at least one). Each sector's leaf is its Keccak-256
//! hash. Sectors group into 256 KiB segments of 1024 sectors; the last segment holds
//! whatever padded sectors remain. A segment's root is the tree over its sector leaves,
//! and the file's root is the tree over its segment roots. Every tree pairs nodes left to
//! right, and an odd node at the end of a level moves up a level unchanged.
//!
//! This follows the 0G Rust SDK's tree exactly; `tests/golden.rs` checks it against
//! vectors the SDK wrote.

use serde::{Deserialize, Serialize};
use sha3::{Digest, Keccak256};

use crate::error::{Error, Result};

/// Bytes per 0G sector, the leaf of the tree (0G also calls it a flow entry).
pub const SECTOR_SIZE: usize = 256;
/// Sectors per 0G segment.
pub const SECTORS_PER_SEGMENT: usize = 1024;
/// Bytes per 0G segment: 256 KiB, the unit storage nodes upload and serve.
pub const SEGMENT_SIZE: usize = SECTOR_SIZE * SECTORS_PER_SEGMENT;

/// A Keccak-256 hash.
pub type Hash = [u8; 32];

/// A file's 0G Merkle tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MerkleTree {
    /// The tree above the segments, bottom up: segment roots first, the file root last.
    levels: Vec<Vec<Hash>>,
    nodes: Vec<SubmissionNode>,
}

/// One subtree of a file, as the Flow contract's `Submission` lists it.
///
/// A submission splits the padded file into subtrees of falling power-of-two sizes, one
/// per set bit of its padded sector count, and the contract derives the file's root from
/// them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SubmissionNode {
    /// The subtree's Merkle root.
    pub root: Hash,
    /// The subtree's height: it covers `2^height` sectors.
    pub height: u32,
}

/// The proof that a segment belongs to a file: the path from the segment's root up to the
/// file's root, in the shape storage nodes check.
///
/// On the wire it is `{"lemma": ["0x…", …], "path": [true, …]}`, the SDK's and the
/// storage node's `Proof`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Proof {
    /// The segment's root, then the sibling at each level that has one, bottom up, then
    /// the file's root. A one-segment file's proof is just its root.
    #[serde(with = "crate::encoding::hashes")]
    pub lemma: Vec<Hash>,
    /// For each sibling in `lemma`, whether the path runs through the left child there,
    /// so the sibling is on the right.
    pub path: Vec<bool>,
}

impl Proof {
    /// Checks that this proves segment `index` of a file of `num_segments` segments
    /// (padding included) with Merkle root `root`, whose own root is `segment_root`.
    ///
    /// This is the check a storage node runs before it accepts a segment (the 0G SDK's
    /// `Proof::validate_hash`): the lemma has the right length, starts at `segment_root`
    /// and ends at `root`, hashing up along `path` gives `root`, and `path` leads to
    /// position `index`. Unlike the SDK, a one-segment proof must also name `root`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidSegment`] if any check fails.
    pub fn validate(
        &self,
        root: &Hash,
        segment_root: &Hash,
        index: usize,
        num_segments: usize,
    ) -> Result<()> {
        let invalid = |reason| Err(Error::InvalidSegment { index, reason });
        let siblings = self.path.len();
        let expected_lemma = if siblings == 0 { 1 } else { siblings + 2 };
        if self.lemma.len() != expected_lemma {
            return invalid("its proof's lemma does not match its path");
        }
        if self.lemma[0] != *segment_root {
            return invalid("its proof starts at another segment root");
        }
        if self.lemma[self.lemma.len() - 1] != *root {
            return invalid("its proof ends at another file root");
        }
        if self.position(num_segments) != Some(index) {
            return invalid("its proof's path leads to another segment");
        }
        let mut hash = *segment_root;
        for (sibling, &is_left) in self.lemma[1..].iter().zip(&self.path) {
            let (left, right) = if is_left {
                (&hash, sibling)
            } else {
                (sibling, &hash)
            };
            hash = Keccak256::new()
                .chain_update(left)
                .chain_update(right)
                .finalize()
                .into();
        }
        if hash != *root {
            return invalid("hashing up its proof does not give the file root");
        }
        Ok(())
    }

    /// The segment `path` leads to in a tree over `num_segments` leaves, walking down
    /// from the root, or `None` if it runs off the tree. At each level the left subtree
    /// holds the largest power of two of leaves below the level's count.
    fn position(&self, num_segments: usize) -> Option<usize> {
        let mut leaves = num_segments;
        let mut position = 0;
        for &is_left in self.path.iter().rev() {
            let left = leaves.next_power_of_two() / 2;
            if left == 0 {
                return None;
            }
            if is_left {
                leaves = left;
            } else {
                position += left;
                leaves -= left;
            }
        }
        Some(position)
    }
}

impl MerkleTree {
    /// Computes the 0G Merkle tree of `data`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyData`] if `data` is empty.
    pub fn new(data: &[u8]) -> Result<Self> {
        if data.is_empty() {
            return Err(Error::EmptyData);
        }
        let sectors = padded_sectors(data.len().div_ceil(SECTOR_SIZE));
        let segment_roots: Vec<Hash> = (0..sectors)
            .step_by(SECTORS_PER_SEGMENT)
            .map(|first| sector_root(data, first, SECTORS_PER_SEGMENT.min(sectors - first)))
            .collect();

        let nodes = submission_nodes(data, sectors, &segment_roots);

        let mut levels = vec![segment_roots];
        while let Some(top) = levels.last().filter(|level| level.len() > 1) {
            let parents = parent_level(top);
            levels.push(parents);
        }
        Ok(Self { levels, nodes })
    }

    /// The file's Merkle root, which the Flow contract records and storage nodes check
    /// every segment's proof against.
    #[must_use]
    pub fn root(&self) -> Hash {
        // `new` always leaves exactly one hash on top.
        self.levels[self.levels.len() - 1][0]
    }

    /// The submission `nodes` the Flow contract's `Submission` expects, largest first.
    #[must_use]
    pub fn submission_nodes(&self) -> &[SubmissionNode] {
        &self.nodes
    }

    /// How many segments the padded file has. Padding can add whole segments with no
    /// data in them, so this can be more than `data.len().div_ceil(SEGMENT_SIZE)`.
    #[must_use]
    pub fn num_segments(&self) -> usize {
        self.levels[0].len()
    }

    /// The proof of segment `index` against [`root`](Self::root).
    ///
    /// # Errors
    ///
    /// Returns [`Error::SegmentOutOfRange`] if `index` is not below
    /// [`num_segments`](Self::num_segments).
    pub fn proof(&self, index: usize) -> Result<Proof> {
        let segments = self.num_segments();
        if index >= segments {
            return Err(Error::SegmentOutOfRange { index, segments });
        }
        if segments == 1 {
            return Ok(Proof {
                lemma: vec![self.root()],
                path: Vec::new(),
            });
        }

        let mut lemma = Vec::with_capacity(self.levels.len() + 1);
        let mut path = Vec::with_capacity(self.levels.len() - 1);
        lemma.push(self.levels[0][index]);
        let mut pos = index;
        for level in &self.levels[..self.levels.len() - 1] {
            // An odd last node has no sibling: it moved up unchanged.
            if let Some(sibling) = level.get(pos ^ 1) {
                lemma.push(*sibling);
                path.push(pos.is_multiple_of(2));
            }
            pos /= 2;
        }
        lemma.push(self.root());
        Ok(Proof { lemma, path })
    }
}

/// Splits `sectors` padded sectors into the Flow's subtrees, largest first, and computes
/// each one's root. A subtree of a segment or more starts on a segment boundary, so its
/// root is the tree over those segments' roots; smaller ones all sit in the last segment.
fn submission_nodes(data: &[u8], sectors: usize, segment_roots: &[Hash]) -> Vec<SubmissionNode> {
    let mut nodes = Vec::with_capacity(sectors.count_ones() as usize);
    let mut first: usize = 0;
    for height in (0..usize::BITS).rev() {
        let size = 1 << height;
        if sectors & size == 0 {
            continue;
        }
        let root = if size >= SECTORS_PER_SEGMENT {
            // Subtrees come largest first, so every earlier one is a multiple of `size`.
            debug_assert!(first.is_multiple_of(SECTORS_PER_SEGMENT));
            let covered = first / SECTORS_PER_SEGMENT..(first + size) / SECTORS_PER_SEGMENT;
            root_of(segment_roots[covered].to_vec())
        } else {
            sector_root(data, first, size)
        };
        nodes.push(SubmissionNode { root, height });
        first += size;
    }
    nodes
}

/// How many sectors 0G pads a file of `sectors` sectors to: a multiple of
/// `nextPow2(sectors) / 16`, at least one.
pub(crate) fn padded_sectors(sectors: usize) -> usize {
    let unit = (sectors.next_power_of_two() / 16).max(1);
    sectors.div_ceil(unit) * unit
}

/// The root of the tree over `count` sectors of `data` from sector `first`. Sectors past
/// the end of `data` are zeros, as is the rest of a partial last sector.
pub(crate) fn sector_root(data: &[u8], first: usize, count: usize) -> Hash {
    let leaves = (first..first + count)
        .map(|sector| {
            let start = (sector * SECTOR_SIZE).min(data.len());
            let end = (start + SECTOR_SIZE).min(data.len());
            let bytes = &data[start..end];
            Keccak256::new()
                .chain_update(bytes)
                .chain_update(&[0; SECTOR_SIZE][bytes.len()..])
                .finalize()
                .into()
        })
        .collect();
    root_of(leaves)
}

/// The root of the tree over `level`, which must not be empty.
fn root_of(mut level: Vec<Hash>) -> Hash {
    while level.len() > 1 {
        level = parent_level(&level);
    }
    level[0]
}

/// The level above `level`: each pair hashed together, and an odd last node moved up as
/// it is.
fn parent_level(level: &[Hash]) -> Vec<Hash> {
    level
        .chunks(2)
        .map(|pair| match pair {
            [left, right] => Keccak256::new()
                .chain_update(left)
                .chain_update(right)
                .finalize()
                .into(),
            [odd] => *odd,
            _ => unreachable!("chunks(2) yields one or two nodes"),
        })
        .collect()
}
