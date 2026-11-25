//! The Commit pipeline and the read path (SPEC §5.4, §5.5).
//!
//! [`seed`] commits a [`SourceDir`] to a [`Storage`] as one Drive and returns its new
//! [`Head`]. [`read`] fetches a byte range of a file back, and [`cat`] reads a whole
//! file. Everything the engine handles stays in RAM (SPEC §1).
//!
//! ## How a Commit is laid out
//!
//! All of a Commit's encrypted Chunks and Manifest nodes ride in one set of Packs
//! submitted together (ADR-0004). Items are appended depth-first, so every Chunk and
//! child node lands before the node that points at it.
//!
//! 0G assigns the Packs' transaction sequence numbers only when the Commit lands, so a
//! node points into its own Commit with a Pack-relative reference: "`n` Packs before the
//! Pack holding me" (SPEC §5.3, [`PackRef::Relative`]). To fill that in, the engine must
//! know which Pack the node itself lands in before sealing it. Both kinds of reference
//! encode to the same width, so the node's size is known before its references are, and
//! [`PackSet::next_pack_index`] says where a node of that size goes.
//!
//! Chunks already present in the Drive are not re-uploaded: their IDs are recognised from
//! the previous Head and their existing absolute locations are reused (ADR-0002).

use std::collections::HashMap;

use crate::chunk::chunk_file;
use crate::crypto::{ChunkId, Cipher, DriveKey, DriveKeys, SEAL_OVERHEAD};
use crate::error::{Error, Result};
use crate::manifest::{ChunkRef, Entry, FileNode, FolderNode, Kind, Location, PackRef, Ref};
use crate::pack::{Pack, PackSet, PackSlot};
use crate::source::{SourceDir, SourceEntry};
use crate::storage::{Storage, TxSeq};

/// A Drive as a client holds it: its ID and its Drive Keys, one per Drive Key Generation
/// (SPEC §5.1, ADR-0017).
///
/// The newest Drive Key reaches the client wrapped under its Workspace Key, or sealed to an
/// Agent, from the Drive's Durable Object, with the older ones encrypted under it; this is
/// them once opened. Its `Debug` output leaves the keys out.
#[derive(Clone)]
pub struct Drive {
    /// The random 32-byte Drive ID carried in every Pack's 0G tag (SPEC §5.2).
    pub id: [u8; 32],
    /// The Drive Keys.
    pub keys: DriveKeys,
}

impl Drive {
    /// A new Drive with a random Drive ID and Drive Key, at its first generation.
    #[must_use]
    pub fn generate() -> Self {
        Self {
            id: random_drive_id(),
            keys: DriveKeys::first(DriveKey::generate()),
        }
    }
}

impl std::fmt::Debug for Drive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drive")
            .field("id", &crate::crypto::hex_prefix(&self.id))
            .finish_non_exhaustive()
    }
}

/// A Drive's Head: where the root folder node of its latest Manifest lives (SPEC §5.3).
///
/// It lives in the Drive's Durable Object and moves only by compare-and-swap. It holds no
/// secret: the node it points at is sealed under the Drive Key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    /// Where the root folder node lives.
    pub root: Location,
}

/// Commits `dir` to `storage` as the whole content of `drive`, and returns its new
/// [`Head`].
///
/// Pass the Drive's current Head as `prior` to commit a new version of it; Chunks it
/// already holds are recognised and not re-uploaded (ADR-0002). Pass `None` for a Drive's
/// first Commit. Moving the Head to the result is the caller's job.
///
/// # Errors
///
/// Returns an [`Error`] if encryption, Pack layout or the Commit fails, or
/// [`Error::Storage`] if the backend does not return one consecutive sequence number per
/// Pack.
pub fn seed<S: Storage>(
    storage: &S,
    drive: &Drive,
    dir: &SourceDir,
    prior: Option<Head>,
) -> Result<Head> {
    let cipher = drive.keys.cipher();

    // Chunks already in the Drive, from the previous Head, so they are not re-uploaded.
    let known = match prior {
        Some(h) => read_known_chunks(storage, &cipher, h.root)?,
        None => HashMap::new(),
    };

    let built = build_commit(&cipher, dir, known)?;
    let seqs = storage.commit(&drive.id, &built.packs)?;
    check_consecutive(&seqs, built.packs.len())?;

    Ok(Head {
        root: Location {
            tx_seq: seqs[built.root.pack_index],
            offset: built.root.offset,
            length: built.root.length,
        },
    })
}

/// Reads the byte range `[offset, offset + length)` of the file at `path` in `drive` as of
/// `head`.
///
/// Only the Chunks that cover the range are fetched and decrypted (SPEC §5.4). `path` is
/// slash-separated and relative to the Drive root.
///
/// # Errors
///
/// Returns [`Error::NotFound`] or [`Error::WrongKind`] if the path does not name a file,
/// [`Error::RangeOutOfBounds`] if the range runs past the file, or [`Error::Decrypt`] if a
/// Chunk fails its integrity check.
pub fn read<S: Storage>(
    storage: &S,
    drive: &Drive,
    head: Head,
    path: &str,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>> {
    let cipher = drive.keys.cipher();
    let (file, holder) = resolve_file(storage, &cipher, head.root, path)?;
    read_file_range(storage, &cipher, &file, holder, offset, length)
}

/// Reads a whole file at `path` in `drive` as of `head`.
///
/// # Errors
///
/// Same as [`read`].
pub fn cat<S: Storage>(storage: &S, drive: &Drive, head: Head, path: &str) -> Result<Vec<u8>> {
    let cipher = drive.keys.cipher();
    let (file, holder) = resolve_file(storage, &cipher, head.root, path)?;
    read_file_range(storage, &cipher, &file, holder, 0, file.size)
}

/// Fetches and decrypts the Chunks of `file` that cover a byte range. `holder` is the
/// Pack the file node was read from, which its Pack-relative references count from.
fn read_file_range<S: Storage>(
    storage: &S,
    cipher: &Cipher,
    file: &FileNode,
    holder: TxSeq,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(length as usize);
    for hit in file.chunks_for_range(offset, length)? {
        let sealed = fetch(storage, hit.chunk.location.resolve(holder)?)?;
        let plain = cipher.open_chunk(&sealed)?;
        let start = hit.skip as usize;
        let end = start + hit.take as usize;
        out.extend_from_slice(&plain[start..end]);
    }
    Ok(out)
}

// --- Commit layout ----------------------------------------------------------

/// The result of laying out one Commit.
struct Built {
    packs: Vec<Pack>,
    root: PackSlot,
}

/// Where an item a node points at lives.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Target {
    /// In a Pack from an earlier Commit.
    Earlier(Location),
    /// In this Commit's Pack set.
    InCommit(PackSlot),
}

impl Target {
    /// The reference to store in a node that lands in Pack `holder` of this Commit.
    pub(crate) fn to_ref(self, holder: usize) -> Ref {
        match self {
            Self::Earlier(location) => Ref::absolute(location),
            Self::InCommit(slot) => {
                debug_assert!(slot.pack_index <= holder, "targets precede their holder");
                Ref {
                    pack: PackRef::Relative {
                        packs_back: (holder - slot.pack_index) as u64,
                    },
                    offset: slot.offset,
                    length: slot.length,
                }
            }
        }
    }
}

/// Lays out a whole Commit into Packs, sealing every Chunk and Manifest node.
///
/// `chunks` starts as the Chunks already in the Drive and gains each new Chunk as it is
/// sealed, so a Chunk repeated within one seed is also stored once.
fn build_commit(
    cipher: &Cipher,
    dir: &SourceDir,
    mut chunks: HashMap<ChunkId, Target>,
) -> Result<Built> {
    let mut set = PackSet::new();
    let root = build_dir(cipher, dir, &mut chunks, &mut set)?;
    Ok(Built {
        packs: set.finish(),
        root,
    })
}

/// Builds a folder node and all its descendants, returning where the folder node landed.
fn build_dir(
    cipher: &Cipher,
    dir: &SourceDir,
    chunks: &mut HashMap<ChunkId, Target>,
    set: &mut PackSet,
) -> Result<PackSlot> {
    let mut children = Vec::new();
    for (name, entry) in dir.iter() {
        let (kind, slot) = match entry {
            SourceEntry::File(bytes) => (Kind::File, build_file(cipher, bytes, chunks, set)?),
            SourceEntry::Dir(sub) => (Kind::Dir, build_dir(cipher, sub, chunks, set)?),
        };
        children.push((name, kind, slot));
    }
    let (slot, _) = append_node(
        cipher,
        set,
        |holder| FolderNode {
            entries: children
                .iter()
                .map(|&(name, kind, slot)| Entry {
                    name: name.to_string(),
                    kind,
                    node: Target::InCommit(slot).to_ref(holder),
                })
                .collect(),
        },
        FolderNode::encode,
    )?;
    Ok(slot)
}

/// Builds a file node, chunking and (unless already present) sealing each Chunk.
fn build_file(
    cipher: &Cipher,
    bytes: &[u8],
    chunks: &mut HashMap<ChunkId, Target>,
    set: &mut PackSet,
) -> Result<PackSlot> {
    let mut parts = Vec::new();
    for plain in chunk_file(bytes) {
        let id = cipher.chunk_id(plain.data);
        // Reuse a Chunk already in the Drive (prior Head) or already added this Commit.
        let target = match chunks.get(&id) {
            Some(&existing) => existing,
            None => {
                let slot = set.append(&cipher.seal_chunk(plain.data)?);
                let target = Target::InCommit(slot);
                chunks.insert(id, target);
                target
            }
        };
        parts.push((id, plain.data.len() as u64, target));
    }
    let (slot, _) = append_node(
        cipher,
        set,
        |holder| FileNode {
            size: bytes.len() as u64,
            chunks: parts
                .iter()
                .map(|&(id, plain_len, target)| ChunkRef {
                    id: *id.as_bytes(),
                    plain_len,
                    location: target.to_ref(holder),
                })
                .collect(),
        },
        FileNode::encode,
    )?;
    Ok(slot)
}

/// Seals a Manifest node and appends it to the Pack set. Returns where it landed and the
/// node as it was sealed.
///
/// `build` makes the node for a given holder Pack index, and `encode` turns it into
/// plaintext. Its length does not depend on the index (references are fixed-width), so
/// the engine encodes once to learn the size, asks the set which Pack a node of that size
/// lands in, then builds and encodes it for real with that index.
pub(crate) fn append_node<N>(
    cipher: &Cipher,
    set: &mut PackSet,
    build: impl Fn(usize) -> N,
    encode: impl Fn(&N) -> Result<Vec<u8>>,
) -> Result<(PackSlot, N)> {
    // Any index at or after every handed-out slot is a valid probe.
    let probe = encode(&build(set.next_pack_index(0)))?;
    let holder = set.next_pack_index((probe.len() + SEAL_OVERHEAD) as u64);
    let node = build(holder);
    let plain = encode(&node)?;
    debug_assert_eq!(plain.len(), probe.len(), "node size depends on its refs");
    let slot = set.append(&cipher.seal_manifest(&plain)?);
    debug_assert_eq!(slot.pack_index, holder, "node landed in an unexpected Pack");
    Ok((slot, node))
}

/// Checks the backend returned one consecutive sequence number per Pack, which
/// Pack-relative references depend on (ADR-0004: one `batchSubmit` per Commit).
pub(crate) fn check_consecutive(seqs: &[TxSeq], pack_count: usize) -> Result<()> {
    let consecutive = seqs
        .windows(2)
        .all(|w| w[0].0.checked_add(1) == Some(w[1].0));
    if seqs.len() != pack_count || !consecutive {
        return Err(Error::Storage(format!(
            "expected {pack_count} consecutive Pack sequence numbers, got {seqs:?}"
        )));
    }
    Ok(())
}

// --- Reading ----------------------------------------------------------------

/// Fetches the sealed bytes at an absolute location.
fn fetch<S: Storage>(storage: &S, location: Location) -> Result<Vec<u8>> {
    storage.read_range(location.tx_seq, location.offset, location.length)
}

/// Fetches, decrypts and decodes the folder node at `location`.
fn load_folder<S: Storage>(storage: &S, cipher: &Cipher, location: Location) -> Result<FolderNode> {
    FolderNode::decode(&cipher.open_manifest(&fetch(storage, location)?)?)
}

/// Fetches, decrypts and decodes the file node at `location`.
fn load_file<S: Storage>(storage: &S, cipher: &Cipher, location: Location) -> Result<FileNode> {
    FileNode::decode(&cipher.open_manifest(&fetch(storage, location)?)?)
}

/// Walks `path` from the root folder down to the file node it names. Returns the node
/// and the Pack it was read from, which its Chunk references are relative to.
fn resolve_file<S: Storage>(
    storage: &S,
    cipher: &Cipher,
    root: Location,
    path: &str,
) -> Result<(FileNode, TxSeq)> {
    let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    if components.is_empty() {
        return Err(Error::WrongKind {
            expected: "file",
            path: path.to_string(),
        });
    }

    let mut folder_at = root;
    let mut folder = load_folder(storage, cipher, folder_at)?;
    for (i, component) in components.iter().enumerate() {
        let entry = folder
            .child(component)
            .ok_or_else(|| Error::NotFound(path.to_string()))?;
        let child_at = entry.node.resolve(folder_at.tx_seq)?;
        let last = i + 1 == components.len();
        match (entry.kind, last) {
            (Kind::File, true) => {
                return Ok((load_file(storage, cipher, child_at)?, child_at.tx_seq));
            }
            (Kind::Dir, false) => {
                folder = load_folder(storage, cipher, child_at)?;
                folder_at = child_at;
            }
            (Kind::File, false) | (Kind::Dir, true) => {
                return Err(Error::WrongKind {
                    expected: if last { "file" } else { "directory" },
                    path: path.to_string(),
                });
            }
        }
    }
    unreachable!("the loop returns on the last component")
}

/// Walks a Drive's Manifest from `root` and collects every Chunk ID it already holds,
/// with its absolute location, so a re-seed can skip re-uploading Chunks (ADR-0002).
fn read_known_chunks<S: Storage>(
    storage: &S,
    cipher: &Cipher,
    root: Location,
) -> Result<HashMap<ChunkId, Target>> {
    let mut known = HashMap::new();
    collect_chunks(storage, cipher, root, &mut known)?;
    Ok(known)
}

/// Depth-first walk that records every Chunk a folder subtree references.
fn collect_chunks<S: Storage>(
    storage: &S,
    cipher: &Cipher,
    folder_at: Location,
    known: &mut HashMap<ChunkId, Target>,
) -> Result<()> {
    let folder = load_folder(storage, cipher, folder_at)?;
    for entry in &folder.entries {
        let child_at = entry.node.resolve(folder_at.tx_seq)?;
        match entry.kind {
            Kind::Dir => collect_chunks(storage, cipher, child_at, known)?,
            Kind::File => {
                let file = load_file(storage, cipher, child_at)?;
                for chunk in file.chunks {
                    let location = chunk.location.resolve(child_at.tx_seq)?;
                    known
                        .entry(ChunkId::from_bytes(chunk.id))
                        .or_insert(Target::Earlier(location));
                }
            }
        }
    }
    Ok(())
}

/// A fresh random Drive ID (SPEC §5.3).
fn random_drive_id() -> [u8; 32] {
    use rand::RngCore;
    let mut id = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut id);
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_sequence_numbers_pass() {
        assert!(check_consecutive(&[TxSeq(4), TxSeq(5), TxSeq(6)], 3).is_ok());
    }

    #[test]
    fn a_gap_in_sequence_numbers_is_rejected() {
        assert!(matches!(
            check_consecutive(&[TxSeq(4), TxSeq(6)], 2),
            Err(Error::Storage(_))
        ));
    }

    #[test]
    fn the_wrong_number_of_sequence_numbers_is_rejected() {
        assert!(matches!(
            check_consecutive(&[TxSeq(4)], 2),
            Err(Error::Storage(_))
        ));
    }
}
