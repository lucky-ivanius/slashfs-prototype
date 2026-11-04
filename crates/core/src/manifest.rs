//! The Manifest tree: encrypted folder and Chunk-list nodes (SPEC §5.3).
//!
//! A Manifest is a tree of nodes, each sealed with the Drive's Manifest key (ADR-0002)
//! and stored in a Pack beside the Chunks it describes (SPEC §5.3):
//!
//! - a [`FolderNode`] has one entry per child, naming it and pointing at the child node;
//! - a [`FileNode`] lists the Chunks that make up a file, in order.
//!
//! Every reference is a [`Ref`]: which Pack holds the item, plus the item's offset and
//! length within it. The Head points at the root folder node. Old nodes are never
//! rewritten, so every past Head stays readable (SPEC §5.3).
//!
//! ## Pack-relative references
//!
//! 0G assigns a Pack's transaction sequence number only when the Commit's transaction
//! lands, so a node cannot know the absolute number of a Pack in its own Commit while it
//! is being sealed. References into the same Commit are therefore relative to the Pack
//! that holds the referring node (SPEC §5.3): [`PackRef::Relative`] counts Packs back from
//! it. A Commit's Packs are submitted in one `batchSubmit`, so they get consecutive
//! sequence numbers, and children are always appended before their parents. References to
//! Chunks reused from an earlier Commit are [`PackRef::Absolute`].
//!
//! [`Ref::resolve`] turns a stored reference into an absolute [`Location`] given the
//! sequence number of the Pack the reference was read from.

use serde::{Deserialize, Serialize};

use crate::crypto::CHUNK_ID_LEN;
use crate::error::{Error, Result};
use crate::storage::TxSeq;

/// Which Pack a [`Ref`] points into.
///
/// Both variants encode to the same width, so a node's encoded size does not depend on
/// which kind of reference it holds. The engine relies on this to know which Pack a node
/// lands in before it fills in the node's references.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PackRef {
    /// A Pack from an earlier Commit, named by its 0G transaction sequence number.
    Absolute(TxSeq),
    /// A Pack in the same Commit as the referring node: `packs_back` Packs before the
    /// Pack holding that node (0 means the same Pack).
    Relative {
        /// How many Packs before the holder's Pack the target is.
        packs_back: u64,
    },
}

/// A stored location of an item: which Pack, and where inside it (SPEC §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ref {
    /// The Pack holding the item.
    pub pack: PackRef,
    /// The item's byte offset within the Pack.
    pub offset: u64,
    /// The item's length in bytes.
    pub length: u64,
}

impl Ref {
    /// A reference to an item at a known absolute location.
    #[must_use]
    pub fn absolute(location: Location) -> Self {
        Self {
            pack: PackRef::Absolute(location.tx_seq),
            offset: location.offset,
            length: location.length,
        }
    }

    /// Resolves the reference to an absolute location. `holder` is the transaction
    /// sequence number of the Pack the reference was read from.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidRef`] if a relative reference points before the first
    /// Pack on 0G, which only a malformed node can do.
    pub fn resolve(self, holder: TxSeq) -> Result<Location> {
        let tx_seq = match self.pack {
            PackRef::Absolute(seq) => seq,
            PackRef::Relative { packs_back } => TxSeq(
                holder
                    .0
                    .checked_sub(packs_back)
                    .ok_or(Error::InvalidRef { holder, packs_back })?,
            ),
        };
        Ok(Location {
            tx_seq,
            offset: self.offset,
            length: self.length,
        })
    }
}

/// An absolute location on 0G: the Pack's transaction sequence number, and the item's
/// offset and length within it. The Head's root and every storage read use this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Location {
    /// The Flow transaction sequence number of the Pack holding the item.
    pub tx_seq: TxSeq,
    /// The item's byte offset within the Pack.
    pub offset: u64,
    /// The item's length in bytes.
    pub length: u64,
}

/// Whether a folder entry points at a sub-folder or a file (SPEC §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// A sub-folder: the entry's `node` is a [`FolderNode`].
    Dir,
    /// A file: the entry's `node` is a [`FileNode`].
    File,
}

/// One child of a folder: its name, kind, and the location of its node (SPEC §5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The child's name within the folder (only ever stored encrypted, SPEC §10).
    pub name: String,
    /// Whether the child is a folder or a file.
    pub kind: Kind,
    /// Where the child's node lives.
    pub node: Ref,
}

/// A folder node: its children, sorted by name for a stable encoding (SPEC §5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FolderNode {
    /// The folder's entries.
    pub entries: Vec<Entry>,
}

impl FolderNode {
    /// Finds a child by name.
    #[must_use]
    pub fn child(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    /// Serializes the node to bytes, ready to seal.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Manifest`] if encoding fails.
    pub fn encode(&self) -> Result<Vec<u8>> {
        bincode::serialize(self).map_err(Error::Manifest)
    }

    /// Deserializes a node from decrypted bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Manifest`] if the bytes are not a valid folder node.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        bincode::deserialize(bytes).map_err(Error::Manifest)
    }
}

/// One Chunk reference inside a file node: the Chunk ID and where its ciphertext lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    /// The keyed-BLAKE3 Chunk ID (ADR-0002), used for dedup within the Drive.
    pub id: [u8; CHUNK_ID_LEN],
    /// The length of the Chunk's *plaintext*, so reads can map a byte range to Chunks
    /// without first decrypting them (SPEC §5.4).
    pub plain_len: u64,
    /// Where the sealed Chunk lives.
    pub location: Ref,
}

/// A file node: the file's size and the Chunks that make it up, in order (SPEC §5.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FileNode {
    /// The file's total size in bytes.
    pub size: u64,
    /// The file's Chunks, in order. Concatenating their plaintext rebuilds the file.
    pub chunks: Vec<ChunkRef>,
}

impl FileNode {
    /// Serializes the node to bytes, ready to seal.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Manifest`] if encoding fails.
    pub fn encode(&self) -> Result<Vec<u8>> {
        bincode::serialize(self).map_err(Error::Manifest)
    }

    /// Deserializes a node from decrypted bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Manifest`] if the bytes are not a valid file node.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        bincode::deserialize(bytes).map_err(Error::Manifest)
    }

    /// Returns the Chunks that cover the byte range `[offset, offset + length)`, each
    /// paired with how much of the range falls in that Chunk.
    ///
    /// This is how a ranged read maps to Chunks without touching the others (SPEC §5.4):
    /// only the returned Chunks need to be fetched and decrypted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RangeOutOfBounds`] if the range runs past the end of the file.
    pub fn chunks_for_range(&self, offset: u64, length: u64) -> Result<Vec<RangeHit>> {
        let end = offset + length;
        if end > self.size {
            return Err(Error::RangeOutOfBounds {
                offset,
                end,
                size: self.size,
            });
        }
        let mut hits = Vec::new();
        let mut chunk_start = 0u64;
        for chunk in &self.chunks {
            let chunk_end = chunk_start + chunk.plain_len;
            // Does this Chunk overlap the requested range?
            if chunk_end > offset && chunk_start < end {
                let take_start = offset.max(chunk_start);
                let take_end = end.min(chunk_end);
                hits.push(RangeHit {
                    chunk: *chunk,
                    skip: take_start - chunk_start,
                    take: take_end - take_start,
                });
            }
            chunk_start = chunk_end;
            if chunk_start >= end {
                break;
            }
        }
        Ok(hits)
    }
}

/// One Chunk that a ranged read must touch, and which of its bytes to keep (SPEC §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeHit {
    /// The Chunk to fetch and decrypt.
    pub chunk: ChunkRef,
    /// Bytes to drop from the front of the decrypted Chunk.
    pub skip: u64,
    /// Bytes to keep after `skip`.
    pub take: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk_ref(id: u8, plain_len: u64) -> ChunkRef {
        ChunkRef {
            id: [id; CHUNK_ID_LEN],
            plain_len,
            location: Ref {
                pack: PackRef::Absolute(TxSeq(0)),
                offset: 0,
                length: plain_len + 40,
            },
        }
    }

    #[test]
    fn folder_node_round_trips() {
        let node = FolderNode {
            entries: vec![Entry {
                name: "notes.txt".to_string(),
                kind: Kind::File,
                node: Ref {
                    pack: PackRef::Relative { packs_back: 1 },
                    offset: 128,
                    length: 64,
                },
            }],
        };
        let decoded = FolderNode::decode(&node.encode().unwrap()).unwrap();
        assert_eq!(decoded, node);
    }

    #[test]
    fn absolute_and_relative_refs_encode_to_the_same_width() {
        let encoded_len = |pack| {
            FolderNode {
                entries: vec![Entry {
                    name: "a".to_string(),
                    kind: Kind::Dir,
                    node: Ref {
                        pack,
                        offset: 0,
                        length: 0,
                    },
                }],
            }
            .encode()
            .unwrap()
            .len()
        };
        assert_eq!(
            encoded_len(PackRef::Absolute(TxSeq(u64::MAX))),
            encoded_len(PackRef::Relative { packs_back: 0 }),
        );
    }

    #[test]
    fn a_relative_ref_resolves_against_the_holding_pack() {
        let r = Ref {
            pack: PackRef::Relative { packs_back: 2 },
            offset: 10,
            length: 20,
        };
        assert_eq!(
            r.resolve(TxSeq(100)).unwrap(),
            Location {
                tx_seq: TxSeq(98),
                offset: 10,
                length: 20
            }
        );
    }

    #[test]
    fn an_absolute_ref_ignores_the_holding_pack() {
        let r = Ref {
            pack: PackRef::Absolute(TxSeq(7)),
            offset: 1,
            length: 2,
        };
        assert_eq!(r.resolve(TxSeq(100)).unwrap().tx_seq, TxSeq(7));
    }

    #[test]
    fn a_relative_ref_before_the_first_pack_is_rejected() {
        let r = Ref {
            pack: PackRef::Relative { packs_back: 5 },
            offset: 0,
            length: 1,
        };
        assert!(matches!(r.resolve(TxSeq(3)), Err(Error::InvalidRef { .. })));
    }

    #[test]
    fn file_node_round_trips() {
        let node = FileNode {
            size: 300,
            chunks: vec![chunk_ref(1, 100), chunk_ref(2, 200)],
        };
        let decoded = FileNode::decode(&node.encode().unwrap()).unwrap();
        assert_eq!(decoded, node);
    }

    #[test]
    fn a_range_in_the_middle_hits_only_the_covering_chunks() {
        // Three 100-byte chunks: [0,100) [100,200) [200,300).
        let node = FileNode {
            size: 300,
            chunks: vec![chunk_ref(1, 100), chunk_ref(2, 100), chunk_ref(3, 100)],
        };
        // Read [150, 250): touches chunk 2 (half) and chunk 3 (half), not chunk 1.
        let hits = node.chunks_for_range(150, 100).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].chunk.id, [2; CHUNK_ID_LEN]);
        assert_eq!((hits[0].skip, hits[0].take), (50, 50));
        assert_eq!(hits[1].chunk.id, [3; CHUNK_ID_LEN]);
        assert_eq!((hits[1].skip, hits[1].take), (0, 50));
    }

    #[test]
    fn a_range_fully_inside_one_chunk_hits_only_that_chunk() {
        let node = FileNode {
            size: 300,
            chunks: vec![chunk_ref(1, 100), chunk_ref(2, 100), chunk_ref(3, 100)],
        };
        let hits = node.chunks_for_range(210, 20).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].chunk.id, [3; CHUNK_ID_LEN]);
        assert_eq!((hits[0].skip, hits[0].take), (10, 20));
    }

    #[test]
    fn a_range_past_the_end_is_rejected() {
        let node = FileNode {
            size: 100,
            chunks: vec![chunk_ref(1, 100)],
        };
        assert!(matches!(
            node.chunks_for_range(50, 100),
            Err(Error::RangeOutOfBounds { .. })
        ));
    }
}
