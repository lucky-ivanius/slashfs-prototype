//! The Commit pipeline and the read path (SPEC §5.4, §5.5).
//!
//! [`seed`] commits a [`SourceDir`] to a [`Storage`] as one Drive and returns its new
//! [`Head`]. [`read`] fetches a byte range of a file back, and [`cat`] reads a whole
//! file. Everything the engine handles stays in RAM (SPEC §1).
//!
//! ## How a Commit is laid out
//!
//! All of a Commit's encrypted Chunks and Manifest nodes ride in one set of Packs
//! submitted together (ADR-0004). A Manifest node must record the absolute 0G location of
//! the nodes and Chunks it points at (SPEC §5.3), but those locations are only known once
//! the Commit's base transaction sequence number is reserved. The engine resolves this in
//! two passes over the same deterministic layout:
//!
//! 1. **Size** the Commit with placeholder references to learn how many Packs it needs
//!    and which Pack each item lands in. The reference fields are fixed-width, so the
//!    layout is identical whatever the reference values.
//! 2. **Reserve** that many sequence numbers, then **build** the Commit again with real
//!    references (`base + pack_index`) and commit it.
//!
//! Chunks already present in the Drive are not re-uploaded: their IDs are recognised from
//! the previous Head and their existing locations are reused (ADR-0002).

use std::collections::HashMap;

use crate::chunk::chunk_file;
use crate::crypto::{ChunkId, Cipher, DriveKey};
use crate::error::{Error, Result};
use crate::manifest::{ChunkRef, Entry, FileNode, FolderNode, Kind, Ref};
use crate::pack::{Pack, PackSet, PackSlot};
use crate::source::{SourceDir, SourceEntry};
use crate::storage::{Storage, TxSeq};

/// A Drive's Head: everything needed to read it back (SPEC §5.3).
///
/// In the full product the root location and Writer Lease live in the Drive's Durable
/// Object and the Drive Key is wrapped under the Master Key (SPEC §4.2). For issue #5 the
/// Head lives in a local dev setting and carries the Drive Key directly, so a seeded
/// Drive can be read back without the Relayer.
#[derive(Clone)]
pub struct Head {
    /// The random 32-byte Drive ID carried in every Pack's 0G tag (SPEC §5.3).
    pub drive_id: [u8; 32],
    /// The Drive Key (dev-only placement; see the type docs).
    pub drive_key: DriveKey,
    /// Where the root folder node lives.
    pub root: Ref,
}

/// Seeds `dir` into `storage` as one Drive and returns its new [`Head`].
///
/// Pass the Drive's previous `head` to commit a new version of an existing Drive; Chunks
/// it already holds are recognised and not re-uploaded (ADR-0002). Pass `None` to create a
/// fresh Drive with a new random Drive ID and Drive Key.
///
/// # Errors
///
/// Returns an [`Error`] if encryption, Pack layout or the Commit fails.
pub fn seed<S: Storage>(storage: &S, dir: &SourceDir, head: Option<&Head>) -> Result<Head> {
    let (drive_id, drive_key) = match head {
        Some(h) => (h.drive_id, h.drive_key.clone()),
        None => (random_drive_id(), DriveKey::generate()),
    };
    let cipher = drive_key.cipher();

    // Chunks already in the Drive, from the previous Head, so they are not re-uploaded.
    let known = match head {
        Some(h) => read_known_chunks(storage, &cipher, h.root)?,
        None => HashMap::new(),
    };

    // Pass 1: size the Commit with placeholder references.
    let sizing = build_commit(&cipher, dir, &known, TxSeq(0))?;
    let pack_count = sizing.packs.len();

    // Reserve the sequence numbers this Commit will occupy, then build it for real.
    let base = storage.reserve(pack_count)?;
    let built = build_commit(&cipher, dir, &known, base)?;

    let seqs = storage.commit(&drive_id, base, &built.packs)?;
    debug_assert_eq!(seqs.first().copied(), Some(base));

    Ok(Head {
        drive_id,
        drive_key,
        root: built.root,
    })
}

/// Reads the byte range `[offset, offset + length)` of the file at `path` under `head`.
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
    head: &Head,
    path: &str,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>> {
    let cipher = head.drive_key.cipher();
    let file = resolve_file(storage, &cipher, head.root, path)?;

    let mut out = Vec::with_capacity(length as usize);
    for hit in file.chunks_for_range(offset, length)? {
        let sealed = storage.read_range(
            hit.chunk.location.tx_seq,
            hit.chunk.location.offset,
            hit.chunk.location.length,
        )?;
        let plain = cipher.open_chunk(&sealed)?;
        let start = hit.skip as usize;
        let end = start + hit.take as usize;
        out.extend_from_slice(&plain[start..end]);
    }
    Ok(out)
}

/// Reads a whole file at `path` under `head`.
///
/// # Errors
///
/// Same as [`read`].
pub fn cat<S: Storage>(storage: &S, head: &Head, path: &str) -> Result<Vec<u8>> {
    let cipher = head.drive_key.cipher();
    let file = resolve_file(storage, &cipher, head.root, path)?;
    read(storage, head, path, 0, file.size)
}

// --- Commit layout ----------------------------------------------------------

/// The result of laying out one Commit.
struct Built {
    packs: Vec<Pack>,
    root: Ref,
}

/// Lays out a whole Commit into Packs, sealing every Chunk and Manifest node.
///
/// `base` is the transaction sequence number Pack 0 will get; references are
/// `base + pack_index`. During the sizing pass `base` is a placeholder (its value does
/// not change the layout, only the bytes inside fixed-width reference fields).
fn build_commit(
    cipher: &Cipher,
    dir: &SourceDir,
    known: &HashMap<ChunkId, ChunkRef>,
    base: TxSeq,
) -> Result<Built> {
    let mut set = PackSet::new();
    // New Chunks seen in this Commit, so a repeated Chunk within one seed is also shared.
    let mut seen: HashMap<ChunkId, ChunkRef> = HashMap::new();
    let root_slot = build_dir(cipher, dir, known, &mut seen, &mut set, base)?;
    let packs = set.finish();
    Ok(Built {
        packs,
        root: slot_to_ref(root_slot, base),
    })
}

/// Builds a folder node and all its descendants, returning where the folder node landed.
fn build_dir(
    cipher: &Cipher,
    dir: &SourceDir,
    known: &HashMap<ChunkId, ChunkRef>,
    seen: &mut HashMap<ChunkId, ChunkRef>,
    set: &mut PackSet,
    base: TxSeq,
) -> Result<PackSlot> {
    let mut entries = Vec::new();
    for (name, entry) in dir.iter() {
        let (kind, node_slot) = match entry {
            SourceEntry::File(bytes) => {
                let slot = build_file(cipher, bytes, known, seen, set, base)?;
                (Kind::File, slot)
            }
            SourceEntry::Dir(sub) => {
                let slot = build_dir(cipher, sub, known, seen, set, base)?;
                (Kind::Dir, slot)
            }
        };
        entries.push(Entry {
            name: name.to_string(),
            kind,
            node: slot_to_ref(node_slot, base),
        });
    }
    let node = FolderNode { entries };
    let sealed = cipher.seal_manifest(&node.encode()?)?;
    Ok(set.append(&sealed))
}

/// Builds a file node, chunking and (unless already present) sealing each Chunk.
fn build_file(
    cipher: &Cipher,
    bytes: &[u8],
    known: &HashMap<ChunkId, ChunkRef>,
    seen: &mut HashMap<ChunkId, ChunkRef>,
    set: &mut PackSet,
    base: TxSeq,
) -> Result<PackSlot> {
    let mut chunks = Vec::new();
    for plain in chunk_file(bytes) {
        let id = cipher.chunk_id(plain.data);
        // Reuse a Chunk already in the Drive (prior Head) or already added this Commit.
        if let Some(existing) = known.get(&id).or_else(|| seen.get(&id)) {
            chunks.push(ChunkRef {
                plain_len: plain.data.len() as u64,
                ..*existing
            });
            continue;
        }
        let sealed = cipher.seal_chunk(plain.data)?;
        let slot = set.append(&sealed);
        let chunk_ref = ChunkRef {
            id: *id.as_bytes(),
            plain_len: plain.data.len() as u64,
            location: slot_to_ref(slot, base),
        };
        seen.insert(id, chunk_ref);
        chunks.push(chunk_ref);
    }
    let node = FileNode {
        size: bytes.len() as u64,
        chunks,
    };
    let sealed = cipher.seal_manifest(&node.encode()?)?;
    Ok(set.append(&sealed))
}

/// Resolves a Commit-relative Pack slot to an absolute reference at `base`.
fn slot_to_ref(slot: PackSlot, base: TxSeq) -> Ref {
    Ref {
        tx_seq: TxSeq(base.0 + slot.pack_index as u64),
        offset: slot.offset,
        length: slot.length,
    }
}

// --- Reading ----------------------------------------------------------------

/// Fetches, decrypts and decodes the folder node at `location`.
fn load_folder<S: Storage>(storage: &S, cipher: &Cipher, location: Ref) -> Result<FolderNode> {
    let sealed = storage.read_range(location.tx_seq, location.offset, location.length)?;
    FolderNode::decode(&cipher.open_manifest(&sealed)?)
}

/// Fetches, decrypts and decodes the file node at `location`.
fn load_file<S: Storage>(storage: &S, cipher: &Cipher, location: Ref) -> Result<FileNode> {
    let sealed = storage.read_range(location.tx_seq, location.offset, location.length)?;
    FileNode::decode(&cipher.open_manifest(&sealed)?)
}

/// Walks `path` from the root folder down to the file node it names.
fn resolve_file<S: Storage>(
    storage: &S,
    cipher: &Cipher,
    root: Ref,
    path: &str,
) -> Result<FileNode> {
    let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    if components.is_empty() {
        return Err(Error::WrongKind {
            expected: "file",
            path: path.to_string(),
        });
    }

    let mut folder = load_folder(storage, cipher, root)?;
    for (i, component) in components.iter().enumerate() {
        let entry = folder
            .child(component)
            .ok_or_else(|| Error::NotFound(path.to_string()))?;
        let last = i + 1 == components.len();
        match (entry.kind, last) {
            (Kind::File, true) => return load_file(storage, cipher, entry.node),
            (Kind::Dir, false) => folder = load_folder(storage, cipher, entry.node)?,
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
/// with its location, so a re-seed can skip re-uploading Chunks (ADR-0002).
fn read_known_chunks<S: Storage>(
    storage: &S,
    cipher: &Cipher,
    root: Ref,
) -> Result<HashMap<ChunkId, ChunkRef>> {
    let mut known = HashMap::new();
    collect_chunks(storage, cipher, root, &mut known)?;
    Ok(known)
}

/// Depth-first walk that records every Chunk a folder subtree references.
fn collect_chunks<S: Storage>(
    storage: &S,
    cipher: &Cipher,
    folder_ref: Ref,
    known: &mut HashMap<ChunkId, ChunkRef>,
) -> Result<()> {
    let folder = load_folder(storage, cipher, folder_ref)?;
    for entry in &folder.entries {
        match entry.kind {
            Kind::Dir => collect_chunks(storage, cipher, entry.node, known)?,
            Kind::File => {
                let file = load_file(storage, cipher, entry.node)?;
                for chunk in file.chunks {
                    known.entry(ChunkId::from_bytes(chunk.id)).or_insert(chunk);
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
