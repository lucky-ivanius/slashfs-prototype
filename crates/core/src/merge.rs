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

pub(crate) type Load<'a> = &'a dyn Fn(Location) -> Result<Arc<Vec<u8>>>;

const MERGE_ATTEMPTS: u32 = 10;

const HEAD_ATTEMPTS: u32 = 5;
const HEAD_RETRY: Duration = Duration::from_secs(1);

pub(crate) struct Merger<'a, S> {
    pub(crate) storage: &'a S,
    pub(crate) cipher: &'a Cipher,
    pub(crate) drive_id: &'a [u8; 32],
    pub(crate) load: Load<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Landing {
    pub(crate) head: Head,
    pub(crate) merges: u32,
}

/// Moves the Head to `ours`, made from `base`, merging path by path with Commits other writers
/// landed since, `ours` winning where both changed. Returns the Head the Drive has now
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
                    base = theirs;
                    ours = target;
                    theirs = current;
                }
                Err(err) => return Err(err),
            }
        }
    }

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

/// Retries while the Coordinator can't be reached. A Head already at `head` counts as moved,
/// since an earlier try may have landed and lost its answer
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

type Child = (Kind, Location);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Merged {
    At(Location),
    New(Vec<(String, Kind, Merged)>),
}

struct MergedDir {
    merged: Merged,
    empty: bool,
}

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

/// Ours lands last, so its version wins. A folder's children still merge one by one, so what
/// only theirs changed inside it survives
fn both_changed(
    load: Load<'_>,
    base: Option<Child>,
    ours: Option<Child>,
    theirs: Option<Child>,
) -> Result<Option<(Kind, Merged)>> {
    let (base_dir, theirs_dir) = (dir_at(base), dir_at(theirs));
    Ok(match ours {
        Some((Kind::Dir, o)) => Some((
            Kind::Dir,
            merge_dir(load, base_dir, Some(o), theirs_dir)?.merged,
        )),
        None if base_dir.is_some() && theirs_dir.is_some() => {
            let dir = merge_dir(load, base_dir, None, theirs_dir)?;
            (!dir.empty).then_some((Kind::Dir, dir.merged))
        }
        _ => ours.map(as_is),
    })
}

fn dir_at(child: Option<Child>) -> Option<Location> {
    match child {
        Some((Kind::Dir, at)) => Some(at),
        _ => None,
    }
}

/// Both missing, the same node, or files with the same Chunks. Folders at different locations
/// count as different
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

fn same_children(out: &[(String, Kind, Merged)], side: &BTreeMap<String, Child>) -> bool {
    out.len() == side.len()
        && out
            .iter()
            .zip(side)
            .all(|((name, kind, merged), (n, &(k, at)))| {
                name == n && *kind == k && *merged == Merged::At(at)
            })
}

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
