use serde::{Deserialize, Serialize};
use sha3::{Digest, Keccak256};

use crate::error::{Error, Result};

pub const SECTOR_SIZE: usize = 256;
pub const SECTORS_PER_SEGMENT: usize = 1024;
pub const SEGMENT_SIZE: usize = SECTOR_SIZE * SECTORS_PER_SEGMENT;

pub type Hash = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MerkleTree {
    levels: Vec<Vec<Hash>>,
    nodes: Vec<SubmissionNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SubmissionNode {
    pub root: Hash,
    /// The subtree covers `2^height` sectors
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Proof {
    #[serde(with = "crate::encoding::hashes")]
    pub lemma: Vec<Hash>,
    /// For each sibling in `lemma`, whether the path runs through the left child, so the
    /// sibling is on the right
    pub path: Vec<bool>,
}

impl Proof {
    /// Runs the check a storage node runs before it accepts a segment. Unlike the SDK, a
    /// one-segment proof must also name `root`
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

    #[must_use]
    pub fn root(&self) -> Hash {
        self.levels[self.levels.len() - 1][0]
    }

    #[must_use]
    pub fn submission_nodes(&self) -> &[SubmissionNode] {
        &self.nodes
    }

    /// Padding included, so this can be more than the segments that hold data
    #[must_use]
    pub fn num_segments(&self) -> usize {
        self.levels[0].len()
    }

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

fn submission_nodes(data: &[u8], sectors: usize, segment_roots: &[Hash]) -> Vec<SubmissionNode> {
    let mut nodes = Vec::with_capacity(sectors.count_ones() as usize);
    let mut first: usize = 0;
    for height in (0..usize::BITS).rev() {
        let size = 1 << height;
        if sectors & size == 0 {
            continue;
        }
        let root = if size >= SECTORS_PER_SEGMENT {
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

pub(crate) fn padded_sectors(sectors: usize) -> usize {
    let unit = (sectors.next_power_of_two() / 16).max(1);
    sectors.div_ceil(unit) * unit
}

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

fn root_of(mut level: Vec<Hash>) -> Hash {
    while level.len() > 1 {
        level = parent_level(&level);
    }
    level[0]
}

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
