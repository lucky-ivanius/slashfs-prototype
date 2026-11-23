//! Background Commits of a mounted Drive's Pending changes (SPEC §5.5).
//!
//! A [`Committer`] watches a [`DriveView`]. A Commit starts once Pending changes have
//! been idle for [`CommitConfig::idle`] (2 s), or straight away once
//! [`CommitConfig::max_pending`] bytes (64 MiB) are Pending. At most one runs at a time;
//! changes made while it runs collect for the next one.
//!
//! A Commit snapshots every changed path, then, without holding up the mount:
//!
//! 1. builds its Packs: the new Chunks of every changed file, cut so that unchanged
//!    Chunks are kept where they are (see [`crate::rechunk`]), and a new Manifest node for
//!    every changed file and every folder above one. Unchanged nodes are pointed at where
//!    they already are, so a Commit holds only what changed (SPEC §5.3);
//! 2. hands them to [`Storage::commit`], which submits them in one 0G transaction, one
//!    `batchSubmit` when there are several Packs (ADR-0004), and returns once they are
//!    finalized;
//! 3. moves the Head by compare-and-swap against the Head it started from, through a
//!    [`HeadStore`] (SPEC §4.2).
//!
//! A failed Commit leaves its changes Pending and is tried again after a pause that grows
//! from [`CommitConfig::retry`] to [`CommitConfig::max_retry`]. If another writer moved
//! the Head, or this device no longer holds the Writer Lease (SPEC §5.6), no Commit can
//! succeed, so none is tried again. The lease keeps the first from happening.

use std::collections::HashMap;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::chunk::MIN_SIZE;
use crate::crypto::ChunkId;
use crate::engine::{Head, Target, append_node, check_consecutive};
use crate::error::{Error, Result};
use crate::manifest::{ChunkRef, Entry, FileNode, FolderNode, Kind, Location};
use crate::pack::{PACK_CAP, PackSet, PackSlot};
use crate::pending::Content;
use crate::rechunk::{Cut, OldChunk, rechunk};
use crate::storage::Storage;
use crate::view::{DriveView, NodeId};

/// Where a Drive's Head lives, and the only way to move it (SPEC §4.2).
pub trait HeadStore: Send + Sync {
    /// Moves the Head of Drive `drive_id` from `expected` (`None` before the first
    /// Commit) to `head`, if it is still `expected` and this device holds the Writer
    /// Lease.
    ///
    /// # Errors
    ///
    /// Returns [`Error::HeadMoved`] with the current Head if it is no longer `expected`,
    /// [`Error::LeaseLost`] if another device holds the Writer Lease, or another [`Error`]
    /// if the Head could not be moved.
    fn move_head(&self, drive_id: &[u8; 32], expected: Option<Head>, head: Head) -> Result<()>;
}

/// When Commits start and how they retry. The defaults are SPEC §6's.
#[derive(Debug, Clone, Copy)]
pub struct CommitConfig {
    /// A Commit starts once changes have been idle this long.
    pub idle: Duration,
    /// A Commit starts straight away once this many bytes are Pending.
    pub max_pending: u64,
    /// The size cap of each Pack.
    pub pack_cap: u64,
    /// How long to wait before trying a failed Commit again. The wait doubles with each
    /// failure in a row.
    pub retry: Duration,
    /// The longest wait between tries.
    pub max_retry: Duration,
}

impl Default for CommitConfig {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(2),
            max_pending: 64 * 1024 * 1024,
            pack_cap: PACK_CAP,
            retry: Duration::from_secs(5),
            max_retry: Duration::from_secs(60),
        }
    }
}

/// How many times a Commit tries to move the Head before it gives up, and how long it
/// waits between tries. Its Packs are already paid for by then.
const HEAD_ATTEMPTS: u32 = 5;
const HEAD_RETRY: Duration = Duration::from_secs(1);

/// What a Drive view has Pending, and how its Commits are going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Whether the view takes no changes, because another device holds the Writer Lease
    /// (SPEC §5.6).
    pub read_only: bool,
    /// The Pending bytes of file content. A change to folders only adds none.
    pub pending_bytes: u64,
    /// The most bytes that may be Pending now. Writes wait beyond it. It shrinks under
    /// memory pressure.
    pub pending_cap: u64,
    /// The read cache's capacity now, in bytes. It shrinks under memory pressure.
    pub cache_capacity: u64,
    /// Whether anything at all is Pending, file content or not.
    pub pending: bool,
    /// Whether a Commit is running.
    pub committing: bool,
    /// Whether Commits have stopped because another writer moved the Head or took the
    /// Writer Lease. [`last_error`](Self::last_error) says which.
    pub blocked: bool,
    /// The latest Commit that landed.
    pub last_commit: Option<CommitRecord>,
    /// Why the latest Commit failed, if it did. Cleared when one lands.
    pub last_error: Option<String>,
}

/// One Commit that landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitRecord {
    /// When its Head moved.
    pub at: SystemTime,
    /// How long it took, from snapshot to Head moved.
    pub took: Duration,
    /// The Head it moved the Drive to.
    pub head: Head,
    /// How many Packs it uploaded, all in one 0G transaction.
    pub packs: usize,
    /// The size of its Packs, after padding.
    pub pack_bytes: u64,
    /// The new Chunks it uploaded.
    pub new_chunks: usize,
    /// The Chunks of changed files it kept where they were.
    pub kept_chunks: usize,
    /// The Manifest nodes it wrote: one per changed file and per folder above one.
    pub nodes: usize,
}

/// Runs a Drive view's Commits on a background thread. See the module docs.
///
/// Dropping it stops it after the Commit it is running, without waiting for that.
pub struct Committer<S: Storage + Send + Sync + 'static> {
    view: Arc<DriveView<S>>,
    thread: Option<JoinHandle<()>>,
}

impl<S: Storage + Send + Sync + 'static> Committer<S> {
    /// Starts Committing `view`'s changes, moving the Head through `heads`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Internal`] if the thread cannot start.
    pub fn start(
        view: Arc<DriveView<S>>,
        heads: Arc<dyn HeadStore>,
        config: CommitConfig,
    ) -> Result<Self> {
        let worker = Arc::clone(&view);
        let thread = std::thread::Builder::new()
            .name("slashfs-commit".to_string())
            .spawn(move || run(&worker, heads.as_ref(), &config))
            .map_err(|_| Error::Internal("could not start the Commit thread"))?;
        Ok(Self {
            view,
            thread: Some(thread),
        })
    }

    /// Commits whatever is Pending straight away from now on, without waiting for
    /// changes to go idle. For unmounting and quitting.
    pub fn drain(&self) {
        self.view.drain();
    }

    /// Stops, waiting for the Commit it is running to finish first.
    pub fn stop(mut self) {
        self.view.shut_down();
        if let Some(thread) = self.thread.take() {
            // A panic inside a Commit is caught in `run`, so this can only fail if the
            // thread died some other way, and there is nothing left to stop then.
            let _ = thread.join();
        }
    }
}

impl<S: Storage + Send + Sync + 'static> Drop for Committer<S> {
    fn drop(&mut self) {
        self.view.shut_down();
    }
}

/// The Commit thread: one Commit at a time, as they come due.
fn run<S: Storage + Send + Sync + 'static>(
    view: &DriveView<S>,
    heads: &dyn HeadStore,
    config: &CommitConfig,
) {
    while let Some(snapshot) = view.next_snapshot(config) {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            snapshot.and_then(|snapshot| commit(view, heads, config, snapshot))
        }))
        .unwrap_or(Err(Error::Internal("a Commit panicked")));
        match outcome {
            Ok(landed) => view.land(landed),
            Err(err) => {
                tracing::warn!(
                    error = %describe(&err),
                    "Commit failed; its changes stay Pending"
                );
                view.fail(&err, config);
            }
        }
    }
}

/// A Commit error with its causes, for logs and `slashfs status`. Errors that carry a
/// file or folder name can only come from a bug here, and are described without it
/// (SPEC §10).
pub(crate) fn describe(err: &Error) -> String {
    if matches!(
        err,
        Error::NotFound(_)
            | Error::WrongKind { .. }
            | Error::Exists(_)
            | Error::NotEmpty(_)
            | Error::InvalidName(_)
    ) {
        return "internal error: the Commit met a file or folder it did not expect".to_string();
    }
    let mut out = err.to_string();
    let mut cause = std::error::Error::source(err);
    while let Some(source) = cause {
        out.push_str(": ");
        out.push_str(&source.to_string());
        cause = source.source();
    }
    out
}

// --- One Commit --------------------------------------------------------------

/// Every changed path as of one moment, ready to Commit.
pub(crate) struct Snapshot {
    /// The change generation it was taken at.
    pub(crate) generation: u64,
    /// The Head it builds on, which the Head must still be when it moves.
    pub(crate) expected: Option<Head>,
    pub(crate) root: SnapDir,
}

/// A changed folder and its children, in name order.
pub(crate) struct SnapDir {
    pub(crate) id: NodeId,
    pub(crate) entries: Vec<(String, SnapEntry)>,
}

pub(crate) enum SnapEntry {
    /// An unchanged child, which stays where it was committed.
    Clean { kind: Kind, at: Location },
    /// A changed folder.
    Dir(SnapDir),
    /// A changed file.
    File { id: NodeId, content: Content },
}

/// What a landed Commit changes in the view.
pub(crate) struct Landed {
    /// The generation its snapshot was taken at.
    pub(crate) generation: u64,
    pub(crate) head: Head,
    /// Where each node it wrote lives now.
    pub(crate) nodes: Vec<LandedNode>,
    /// Where each new Chunk lives now.
    pub(crate) chunks: Vec<(ChunkId, Location)>,
    pub(crate) record: CommitRecord,
}

pub(crate) struct LandedNode {
    pub(crate) id: NodeId,
    pub(crate) at: Location,
    /// A file's new Chunk list, as it was sealed.
    pub(crate) file: Option<FileNode>,
}

/// Builds, uploads and makes part of the Drive one Commit.
fn commit<S: Storage + Send + Sync + 'static>(
    view: &DriveView<S>,
    heads: &dyn HeadStore,
    config: &CommitConfig,
    snapshot: Snapshot,
) -> Result<Landed> {
    let started = Instant::now();
    let mut builder = Builder {
        view,
        set: PackSet::with_cap(config.pack_cap),
        in_commit: HashMap::new(),
        nodes: Vec::new(),
        chunks: Vec::new(),
        kept_chunks: 0,
    };
    let root = builder.dir(&snapshot.root)?;
    let Builder {
        set,
        nodes,
        chunks,
        kept_chunks,
        ..
    } = builder;
    let packs = set.finish();

    let seqs = view.storage().commit(view.drive_id(), &packs)?;
    check_consecutive(&seqs, packs.len())?;
    let locate = |slot: PackSlot| Location {
        tx_seq: seqs[slot.pack_index],
        offset: slot.offset,
        length: slot.length,
    };
    let head = Head { root: locate(root) };
    move_head(heads, view.drive_id(), snapshot.expected, head)?;

    let record = CommitRecord {
        at: SystemTime::now(),
        took: started.elapsed(),
        head,
        packs: packs.len(),
        pack_bytes: packs.iter().map(|p| p.len()).sum(),
        new_chunks: chunks.len(),
        kept_chunks,
        nodes: nodes.len(),
    };
    Ok(Landed {
        generation: snapshot.generation,
        head,
        nodes: nodes
            .into_iter()
            .map(|(id, slot, file)| LandedNode {
                id,
                at: locate(slot),
                file,
            })
            .collect(),
        chunks: chunks
            .into_iter()
            .map(|(id, slot)| (id, locate(slot)))
            .collect(),
        record,
    })
}

/// Moves the Head, trying again a few times if the Coordinator cannot be reached. A Head that
/// already points at `head` counts as moved: an earlier try landed and its answer was
/// lost.
fn move_head(
    heads: &dyn HeadStore,
    drive_id: &[u8; 32],
    expected: Option<Head>,
    head: Head,
) -> Result<()> {
    let mut attempt = 1;
    loop {
        match heads.move_head(drive_id, expected, head) {
            Ok(()) => return Ok(()),
            Err(Error::HeadMoved { current }) if current == Some(head) => return Ok(()),
            Err(err @ (Error::HeadMoved { .. } | Error::LeaseLost)) => return Err(err),
            Err(err) if attempt >= HEAD_ATTEMPTS => return Err(err),
            Err(_) => {
                attempt += 1;
                std::thread::sleep(HEAD_RETRY);
            }
        }
    }
}

/// Lays out one Commit's Packs, depth first, so every Chunk and child node lands before
/// the node that points at it (SPEC §5.3).
struct Builder<'a, S> {
    view: &'a DriveView<S>,
    set: PackSet,
    /// Chunks sealed into this Commit, so a Chunk repeated within it is stored once.
    in_commit: HashMap<ChunkId, PackSlot>,
    /// Every node written, with a file's new Chunk list.
    nodes: Vec<(NodeId, PackSlot, Option<FileNode>)>,
    /// Every new Chunk sealed.
    chunks: Vec<(ChunkId, PackSlot)>,
    kept_chunks: usize,
}

impl<S: Storage + Send + Sync + 'static> Builder<'_, S> {
    /// Writes a changed folder's descendants, then its node.
    fn dir(&mut self, dir: &SnapDir) -> Result<PackSlot> {
        let mut children = Vec::with_capacity(dir.entries.len());
        for (name, entry) in &dir.entries {
            let (kind, target) = match entry {
                SnapEntry::Clean { kind, at } => (*kind, Target::Earlier(*at)),
                SnapEntry::Dir(sub) => (Kind::Dir, Target::InCommit(self.dir(sub)?)),
                SnapEntry::File { id, content } => {
                    (Kind::File, Target::InCommit(self.file(*id, content)?))
                }
            };
            children.push((name.as_str(), kind, target));
        }
        let (slot, _) = append_node(
            self.view.cipher(),
            &mut self.set,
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
        self.nodes.push((dir.id, slot, None));
        Ok(slot)
    }

    /// Writes a changed file's new Chunks, then its Chunk-list node.
    fn file(&mut self, id: NodeId, content: &Content) -> Result<PackSlot> {
        let old = old_chunks(content)?;
        let view = self.view;
        let cipher = view.cipher();
        let mut parts: Vec<(ChunkId, u64, Target)> = Vec::new();
        rechunk(
            &old,
            content.size,
            |offset, len| view.read_for_commit(content, offset, len),
            |cut| {
                parts.push(match cut {
                    Cut::Keep(old) => {
                        self.kept_chunks += 1;
                        (old.id, old.plain_len, Target::Earlier(old.at))
                    }
                    Cut::New(plain) => {
                        let chunk_id = cipher.chunk_id(plain);
                        let target = if let Some(&slot) = self.in_commit.get(&chunk_id) {
                            Target::InCommit(slot)
                        } else if let Some(at) = view.known_chunk(&chunk_id) {
                            Target::Earlier(at)
                        } else {
                            let slot = self.set.append(&cipher.seal_chunk(plain)?);
                            self.in_commit.insert(chunk_id, slot);
                            self.chunks.push((chunk_id, slot));
                            Target::InCommit(slot)
                        };
                        (chunk_id, plain.len() as u64, target)
                    }
                });
                Ok(())
            },
        )?;
        let (slot, node) = append_node(
            cipher,
            &mut self.set,
            |holder| FileNode {
                size: content.size,
                chunks: parts
                    .iter()
                    .map(|&(chunk_id, plain_len, target)| ChunkRef {
                        id: *chunk_id.as_bytes(),
                        plain_len,
                        location: target.to_ref(holder),
                    })
                    .collect(),
            },
            FileNode::encode,
        )?;
        self.nodes.push((id, slot, Some(node)));
        Ok(slot)
    }
}

/// A changed file's committed Chunks, each marked with whether it can be kept: its bytes
/// are unchanged and still part of the file. A last Chunk that the file has since grown
/// past is kept only if it is at least the minimum Chunk size; a smaller one is cut again
/// together with what was added, so appends do not leave a trail of tiny Chunks.
fn old_chunks(content: &Content) -> Result<Vec<OldChunk>> {
    let Some(base) = &content.base else {
        return Ok(Vec::new());
    };
    let count = base.node.chunks.len();
    let mut start = 0;
    let mut old = Vec::with_capacity(count);
    for (i, chunk) in base.node.chunks.iter().enumerate() {
        let end = start + chunk.plain_len;
        let unchanged =
            end <= content.base_len && end <= content.size && !content.overlay.overlaps(start, end);
        let last = i + 1 == count;
        let keep =
            unchanged && (!last || end == content.size || chunk.plain_len >= u64::from(MIN_SIZE));
        old.push(OldChunk {
            id: ChunkId::from_bytes(chunk.id),
            start,
            plain_len: chunk.plain_len,
            at: chunk.location.resolve(base.holder)?,
            keep,
        });
        start = end;
    }
    Ok(old)
}
