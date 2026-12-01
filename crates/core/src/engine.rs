use std::collections::HashMap;

use crate::chunk::chunk_file;
use crate::crypto::{ChunkId, Cipher, DriveKey, DriveKeys, SEAL_OVERHEAD};
use crate::error::{Error, Result};
use crate::manifest::{ChunkRef, Entry, FileNode, FolderNode, Kind, Location, PackRef, Ref};
use crate::pack::{Pack, PackSet, PackSlot};
use crate::source::{SourceDir, SourceEntry};
use crate::storage::{Storage, TxSeq};

#[derive(Clone)]
pub struct Drive {
    pub id: [u8; 32],
    pub keys: DriveKeys,
}

impl Drive {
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

/// Where the root folder node of a Drive's latest Manifest lives. It moves only by
/// compare-and-swap and holds no secret
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    pub root: Location,
}

/// Commits `dir` as the whole content of `drive` and returns the new Head, without moving the
/// Head. Pass the current Head as `prior` so Chunks the Drive already holds aren't uploaded again
pub fn seed<S: Storage>(
    storage: &S,
    drive: &Drive,
    dir: &SourceDir,
    prior: Option<Head>,
) -> Result<Head> {
    let cipher = drive.keys.cipher();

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

/// Reads `[offset, offset + length)` of the file at `path`, fetching only the Chunks that cover
/// it. Fails with [`Error::RangeOutOfBounds`] if the range runs past the file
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

pub fn cat<S: Storage>(storage: &S, drive: &Drive, head: Head, path: &str) -> Result<Vec<u8>> {
    let cipher = drive.keys.cipher();
    let (file, holder) = resolve_file(storage, &cipher, head.root, path)?;
    read_file_range(storage, &cipher, &file, holder, 0, file.size)
}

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

struct Built {
    packs: Vec<Pack>,
    root: PackSlot,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Target {
    Earlier(Location),
    InCommit(PackSlot),
}

impl Target {
    /// The reference to store in a node that lands in Pack `holder` of this Commit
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

fn build_file(
    cipher: &Cipher,
    bytes: &[u8],
    chunks: &mut HashMap<ChunkId, Target>,
    set: &mut PackSet,
) -> Result<PackSlot> {
    let mut parts = Vec::new();
    for plain in chunk_file(bytes) {
        let id = cipher.chunk_id(plain.data);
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

/// Seals a Manifest node into the Pack set and returns where it landed. References are
/// fixed-width, so a first encoding gives the size, which picks the Pack it lands in
pub(crate) fn append_node<N>(
    cipher: &Cipher,
    set: &mut PackSet,
    build: impl Fn(usize) -> N,
    encode: impl Fn(&N) -> Result<Vec<u8>>,
) -> Result<(PackSlot, N)> {
    let probe = encode(&build(set.next_pack_index(0)))?;
    let holder = set.next_pack_index((probe.len() + SEAL_OVERHEAD) as u64);
    let node = build(holder);
    let plain = encode(&node)?;
    debug_assert_eq!(plain.len(), probe.len(), "node size depends on its refs");
    let slot = set.append(&cipher.seal_manifest(&plain)?);
    debug_assert_eq!(slot.pack_index, holder, "node landed in an unexpected Pack");
    Ok((slot, node))
}

/// Checks for one consecutive sequence number per Pack, which Pack-relative references need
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

fn fetch<S: Storage>(storage: &S, location: Location) -> Result<Vec<u8>> {
    storage.read_range(location.tx_seq, location.offset, location.length)
}

fn load_folder<S: Storage>(storage: &S, cipher: &Cipher, location: Location) -> Result<FolderNode> {
    FolderNode::decode(&cipher.open_manifest(&fetch(storage, location)?)?)
}

fn load_file<S: Storage>(storage: &S, cipher: &Cipher, location: Location) -> Result<FileNode> {
    FileNode::decode(&cipher.open_manifest(&fetch(storage, location)?)?)
}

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

fn read_known_chunks<S: Storage>(
    storage: &S,
    cipher: &Cipher,
    root: Location,
) -> Result<HashMap<ChunkId, Target>> {
    let mut known = HashMap::new();
    collect_chunks(storage, cipher, root, &mut known)?;
    Ok(known)
}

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
