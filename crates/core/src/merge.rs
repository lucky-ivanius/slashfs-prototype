//! Merging Commits that several writers made at once (SPEC §5.6, ADR-0014).
//!
//! A Commit names the Head it started from, and the Coordinator moves the Head by
//! compare-and-swap. When another Commit moved it first, [`land`] merges path by path
//! against the Head both started from (`base`), and tries again on top of the new Head:
//!
//! - a path only one side changed takes that side's version, so changes to different
//!   files always merge;
//! - a path both sides changed takes the version of the Commit that lands last, which is
//!   the one being merged now, whether it is an edit, a delete or a rename. A rename is
//!   two paths: the old one deleted and the new one made.
//!
//! Paths are compared by where their Manifest nodes live first. A Commit points every node
//! it did not change at where it already is (SPEC §5.3), so an unchanged file or folder has
//! the same location on both sides, and only nodes on changed paths are fetched. Two file
//! nodes at different locations are the same version if they hold the same Chunks, as
//! when `slashfs seed` writes every node again. A folder both sides changed is merged child
//! by child, so new folders on both sides, or changes inside a folder the other side
//! deleted, merge too.
//!
//! The merged Manifest reuses every node that is the same as one side's, and writes a new
//! node only for a folder that is neither side's. Those go up in one more 0G transaction,
//! and none at all when the merge is one side's tree as it is.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use crate::commit::HeadStore;
use crate::crypto::Cipher;
use crate::engine::{Drive, Head, Target, append_node, check_consecutive};
use crate::error::{Error, Result};
use crate::manifest::{Entry, FileNode, FolderNode, Kind, Location};
use crate::pack::PackSet;
use crate::storage::Storage;

/// Fetches and opens the Manifest node at a location, and returns its plaintext.
pub(crate) type Load<'a> = &'a dyn Fn(Location) -> Result<Arc<Vec<u8>>>;

/// How many times one Commit merges with another writer's before it gives up and tries
/// again later. Each merge that writes a folder costs one 0G transaction.
const MERGE_ATTEMPTS: u32 = 10;

/// How many times a Head move is tried when the Coordinator can't be reached, and how long
/// to wait between tries. The Commit's Packs are already paid for by then.
const HEAD_ATTEMPTS: u32 = 5;
const HEAD_RETRY: Duration = Duration::from_secs(1);

/// What a Drive's Manifest is read through while merging: storage and the Drive Key, and
/// a way to fetch a Manifest node.
pub(crate) struct Merger<'a, S> {
    pub(crate) storage: &'a S,
    pub(crate) cipher: &'a Cipher,
    pub(crate) drive_id: &'a [u8; 32],
    pub(crate) load: Load<'a>,
}

/// Where a Commit ended up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Landing {
    /// The Head the Drive has now.
    pub(crate) head: Head,
    /// How many times it was merged with another writer's Commit first.
    pub(crate) merges: u32,
}

/// Moves `drive`'s Head to `ours`, a version of the Drive made from `base` (`None` for an
/// empty Drive), merging with every Commit another writer landed since, as the module docs
/// describe. Returns the Head the Drive has now: `ours`, or the merge of it.
///
/// `slashfs seed` lands its Commit with this; a mount's Committer does the same for each
/// of its Commits.
///
/// # Errors
///
/// Returns [`Error::HeadMoved`] if other writers kept moving the Head through every
/// merge, an error from `storage` if a merge could not be read or uploaded, or the
/// [`HeadStore`]'s error if the Head could not be moved.
pub fn land<S: Storage>(
    storage: &S,
    drive: &Drive,
    heads: &dyn HeadStore,
    base: Option<Head>,
    ours: Head,
) -> Result<Head> {
    let cipher = drive.keys.cipher();
    let load = |at: Location| {
        let sealed = storage.read_range(at.tx_seq, at.offset, at.length)?;
        Ok(Arc::new(cipher.open_manifest(&sealed)?))
    };
    let merger = Merger {
        storage,
        cipher: &cipher,
        drive_id: &drive.id,
        load: &load,
    };
    Ok(merger.land(heads, base, ours, base)?.head)
}

impl<S: Storage> Merger<'_, S> {
    /// Moves the Head from `theirs` to `ours`, made from `base`, merging first if the two
    /// differ and again each time another writer wins the compare-and-swap.
    pub(crate) fn land(
        &self,
        heads: &dyn HeadStore,
        mut base: Option<Head>,
        mut ours: Head,
        mut theirs: Option<Head>,
    ) -> Result<Landing> {
        let mut merges = 0;
        loop {
            let target = if theirs == base {
                ours
            } else {
                merges += 1;
                self.merge(base, ours, theirs)?
            };
            if Some(target) == theirs {
                // Every path ours changed is theirs already: there is nothing to move.
                return Ok(Landing {
                    head: target,
                    merges,
                });
            }
            match move_head(
                heads,
                self.drive_id,
                theirs,
                target,
                self.cipher.generation(),
            ) {
                Ok(()) => {
                    return Ok(Landing {
                        head: target,
                        merges,
                    });
                }
                Err(Error::HeadMoved { current }) if merges < MERGE_ATTEMPTS => {
                    // `target` is made from `theirs`; merge it with whatever moved it on.
                    base = theirs;
                    ours = target;
                    theirs = current;
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// The merge of `ours` and `theirs`, both made from `base`, uploaded if it needs any
    /// new node.
    fn merge(&self, base: Option<Head>, ours: Head, theirs: Option<Head>) -> Result<Head> {
        let merged = merge_dir(
            self.load,
            base.map(|h| h.root),
            Some(ours.root),
            theirs.map(|h| h.root),
        )?
        .merged;
        let mut set = PackSet::new();
        let slot = match seal_new(self.cipher, &mut set, &merged)? {
            Target::Earlier(root) => return Ok(Head { root }),
            Target::InCommit(slot) => slot,
        };
        let packs = set.finish();
        let seqs = self.storage.commit(self.drive_id, &packs)?;
        check_consecutive(&seqs, packs.len())?;
        Ok(Head {
            root: Location {
                tx_seq: seqs[slot.pack_index],
                offset: slot.offset,
                length: slot.length,
            },
        })
    }
}

/// Moves the Head, trying again a few times if the Coordinator cannot be reached. A Head that
/// already points at `head` counts as moved: an earlier try landed and its answer was
/// lost.
fn move_head(
    heads: &dyn HeadStore,
    drive_id: &[u8; 32],
    expected: Option<Head>,
    head: Head,
    generation: u32,
) -> Result<()> {
    let mut attempt = 1;
    loop {
        match heads.move_head(drive_id, expected, head, generation) {
            Ok(()) => return Ok(()),
            Err(Error::HeadMoved { current }) if current == Some(head) => return Ok(()),
            Err(err @ (Error::HeadMoved { .. } | Error::OldGeneration | Error::ReadOnly)) => {
                return Err(err);
            }
            Err(err) if attempt >= HEAD_ATTEMPTS => return Err(err),
            Err(_) => {
                attempt += 1;
                std::thread::sleep(HEAD_RETRY);
            }
        }
    }
}

/// A child in a folder: what it is, and where its node lives.
type Child = (Kind, Location);

/// A merged folder or file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Merged {
    /// A node one side already has.
    At(Location),
    /// A folder neither side has, with its children in name order.
    New(Vec<(String, Kind, Merged)>),
}

/// A merged folder, and whether it has no children.
struct MergedDir {
    merged: Merged,
    empty: bool,
}

/// Merges one folder path by path. Any of the three may be missing, which counts as an
/// empty folder.
fn merge_dir(
    load: Load<'_>,
    base: Option<Location>,
    ours: Option<Location>,
    theirs: Option<Location>,
) -> Result<MergedDir> {
    let (in_base, in_ours, in_theirs) = (
        children(load, base)?,
        children(load, ours)?,
        children(load, theirs)?,
    );
    let names: BTreeSet<&String> = in_base
        .keys()
        .chain(in_ours.keys())
        .chain(in_theirs.keys())
        .collect();
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let b = in_base.get(name).copied();
        let o = in_ours.get(name).copied();
        let t = in_theirs.get(name).copied();
        let pick = if same_version(load, o, t)? || same_version(load, t, b)? {
            o.map(as_is)
        } else if same_version(load, o, b)? {
            t.map(as_is)
        } else {
            both_changed(load, b, o, t)?
        };
        if let Some((kind, merged)) = pick {
            out.push((name.clone(), kind, merged));
        }
    }
    let empty = out.is_empty();
    let merged = match (ours, theirs) {
        (Some(at), _) if same_children(&out, &in_ours) => Merged::At(at),
        (_, Some(at)) if same_children(&out, &in_theirs) => Merged::At(at),
        _ => Merged::New(out),
    };
    Ok(MergedDir { merged, empty })
}

/// A path both sides changed. Ours lands last, so its version wins. Where that version is
/// a folder, or ours deleted a folder theirs kept, the folder's children merge one by one,
/// so that what only one side changed inside it survives.
fn both_changed(
    load: Load<'_>,
    base: Option<Child>,
    ours: Option<Child>,
    theirs: Option<Child>,
) -> Result<Option<(Kind, Merged)>> {
    let (base_dir, theirs_dir) = (dir_at(base), dir_at(theirs));
    Ok(match ours {
        // Ours has a folder here, so a folder stays, even an empty one.
        Some((Kind::Dir, o)) => Some((
            Kind::Dir,
            merge_dir(load, base_dir, Some(o), theirs_dir)?.merged,
        )),
        // Ours deleted the folder. It stays only for what theirs added or changed in it.
        None if base_dir.is_some() && theirs_dir.is_some() => {
            let dir = merge_dir(load, base_dir, None, theirs_dir)?;
            (!dir.empty).then_some((Kind::Dir, dir.merged))
        }
        _ => ours.map(as_is),
    })
}

/// Where `child`'s folder node lives, if it is a folder.
fn dir_at(child: Option<Child>) -> Option<Location> {
    match child {
        Some((Kind::Dir, at)) => Some(at),
        _ => None,
    }
}

/// Whether `a` and `b` are the same version of a path: both missing, the same node, or
/// files holding the same Chunks. Two folders at different locations count as different;
/// merging them child by child sorts out what in them is the same.
fn same_version(load: Load<'_>, a: Option<Child>, b: Option<Child>) -> Result<bool> {
    Ok(match (a, b) {
        (None, None) => true,
        (Some((Kind::File, a)), Some((Kind::File, b))) if a != b => {
            same_chunks(&file(load, a)?, &file(load, b)?)
        }
        (Some(a), Some(b)) => a == b,
        _ => false,
    })
}

/// Whether two file nodes hold the same content. A Chunk ID names a Chunk's plaintext
/// (ADR-0002), so equal IDs in the same order are the same bytes.
fn same_chunks(a: &FileNode, b: &FileNode) -> bool {
    a.size == b.size
        && a.chunks.len() == b.chunks.len()
        && a.chunks.iter().zip(&b.chunks).all(|(x, y)| x.id == y.id)
}

fn file(load: Load<'_>, at: Location) -> Result<FileNode> {
    FileNode::decode(&load(at)?)
}

fn as_is((kind, at): Child) -> (Kind, Merged) {
    (kind, Merged::At(at))
}

/// Whether merged children `out` are exactly `side`'s.
fn same_children(out: &[(String, Kind, Merged)], side: &BTreeMap<String, Child>) -> bool {
    out.len() == side.len()
        && out
            .iter()
            .zip(side)
            .all(|((name, kind, merged), (n, &(k, at)))| {
                name == n && *kind == k && *merged == Merged::At(at)
            })
}

/// The children of the folder at `at`, by name, with where each lives. A missing folder
/// has none.
fn children(load: Load<'_>, at: Option<Location>) -> Result<BTreeMap<String, Child>> {
    let Some(at) = at else {
        return Ok(BTreeMap::new());
    };
    FolderNode::decode(&load(at)?)?
        .entries
        .into_iter()
        .map(|entry| Ok((entry.name, (entry.kind, entry.node.resolve(at.tx_seq)?))))
        .collect()
}

/// Seals every new folder of `merged` into `set`, children first, and returns where the
/// top one lives.
fn seal_new(cipher: &Cipher, set: &mut PackSet, merged: &Merged) -> Result<Target> {
    let entries = match merged {
        Merged::At(at) => return Ok(Target::Earlier(*at)),
        Merged::New(entries) => entries,
    };
    let mut children = Vec::with_capacity(entries.len());
    for (name, kind, child) in entries {
        children.push((name.as_str(), *kind, seal_new(cipher, set, child)?));
    }
    let (slot, _) = append_node(
        cipher,
        set,
        |holder| FolderNode {
            entries: children
                .iter()
                .map(|&(name, kind, target)| Entry {
                    name: name.to_string(),
                    kind,
                    node: target.to_ref(holder),
                })
                .collect(),
        },
        FolderNode::encode,
    )?;
    Ok(Target::InCommit(slot))
}
