use serde::{Deserialize, Serialize};

use crate::crypto::CHUNK_ID_LEN;
use crate::error::{Error, Result};
use crate::storage::TxSeq;

/// Which Pack a [`Ref`] points into. `Relative` counts back, within the Commit, from the Pack
/// holding the referring node, and both variants encode to the same width
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PackRef {
    Absolute(TxSeq),
    Relative { packs_back: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ref {
    pub pack: PackRef,
    pub offset: u64,
    pub length: u64,
}

impl Ref {
    #[must_use]
    pub fn absolute(location: Location) -> Self {
        Self {
            pack: PackRef::Absolute(location.tx_seq),
            offset: location.offset,
            length: location.length,
        }
    }

    /// Resolves to an absolute location. Relative references count back from `holder`, the Pack
    /// the reference was read from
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Location {
    pub tx_seq: TxSeq,
    pub offset: u64,
    pub length: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Dir,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub node: Ref,
}

/// A folder node. Its entries are sorted by name, for a stable encoding
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FolderNode {
    pub entries: Vec<Entry>,
}

impl FolderNode {
    #[must_use]
    pub fn child(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        bincode::serialize(self).map_err(Error::Manifest)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        bincode::deserialize(bytes).map_err(Error::Manifest)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub id: [u8; CHUNK_ID_LEN],
    pub plain_len: u64,
    pub location: Ref,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FileNode {
    pub size: u64,
    pub chunks: Vec<ChunkRef>,
}

impl FileNode {
    pub fn encode(&self) -> Result<Vec<u8>> {
        bincode::serialize(self).map_err(Error::Manifest)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        bincode::deserialize(bytes).map_err(Error::Manifest)
    }

    /// The Chunks that cover `[offset, offset + length)`, with which bytes of each to keep. Fails
    /// with [`Error::RangeOutOfBounds`] if the range runs past the file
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeHit {
    pub chunk: ChunkRef,
    pub skip: u64,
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
        let node = FileNode {
            size: 300,
            chunks: vec![chunk_ref(1, 100), chunk_ref(2, 100), chunk_ref(3, 100)],
        };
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
