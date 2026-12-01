use std::collections::HashMap;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::chunk::MIN_SIZE;
use crate::crypto::{ChunkId, Cipher, DriveKeys};
use crate::engine::{Head, Target, append_node, check_consecutive};
use crate::error::{Error, Result};
use crate::manifest::{ChunkRef, Entry, FileNode, FolderNode, Kind, Location};
use crate::merge::Merger;
use crate::pack::{PACK_CAP, PackSet, PackSlot};
use crate::pending::Content;
use crate::rechunk::{Cut, OldChunk, rechunk};
use crate::storage::Storage;
use crate::view::{DriveView, NodeId};

pub trait HeadStore: Send + Sync {
    /// Moves the Head from `expected` (`None` before the first Commit) to `head` by
    /// compare-and-swap. Fails with [`Error::HeadMoved`] if it moved since, or
    /// [`Error::OldGeneration`] if the Drive has a newer generation than `generation`
    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()>;

    fn newest_keys(&self, drive_id: &[u8; 32]) -> Result<DriveKeys>;
}

#[derive(Debug, Clone, Copy)]
pub struct CommitConfig {
    pub idle: Duration,
    pub max_pending: u64,
    pub pack_cap: u64,
    /// Wait before retrying a failed Commit. It doubles with each failure in a row, up to
    /// `max_retry`
    pub retry: Duration,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub pending_bytes: u64,
    /// The most bytes that may be Pending before writes wait. It shrinks under memory pressure
    pub pending_cap: u64,
    pub cache_capacity: u64,
    /// Whether anything is Pending, including changes to folders only
    pub pending: bool,
    pub committing: bool,
    pub last_commit: Option<CommitRecord>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitRecord {
    pub at: SystemTime,
    pub took: Duration,
    pub head: Head,
    /// How many times it was merged with another writer's Commit before its Head move landed
    pub merges: u32,
    pub packs: usize,
    pub pack_bytes: u64,
    pub new_chunks: usize,
    pub kept_chunks: usize,
    pub nodes: usize,
}

/// Runs a Drive view's Commits on a background thread. Dropping it stops it after the running
/// Commit, without waiting for it
pub struct Committer<S: Storage + Send + Sync + 'static> {
    view: Arc<DriveView<S>>,
    thread: Option<JoinHandle<()>>,
}

impl<S: Storage + Send + Sync + 'static> Committer<S> {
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

    /// Commits whatever is Pending right away from now on, without waiting for changes to go idle
    pub fn drain(&self) {
        self.view.drain();
    }

    /// Stops, waiting for the running Commit to finish first
    pub fn stop(mut self) {
        self.view.shut_down();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl<S: Storage + Send + Sync + 'static> Drop for Committer<S> {
    fn drop(&mut self) {
        self.view.shut_down();
    }
}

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

/// Describes a Commit error with its causes, for logs and status. Errors that would carry a file
/// or folder name are described without it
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

pub(crate) struct Snapshot {
    pub(crate) generation: u64,
    pub(crate) base: Option<Head>,
    /// The latest Head the view knows. If it isn't `base`, the Commit is merged with other writers'
    /// Commits before the Head moves
    pub(crate) expected: Option<Head>,
    pub(crate) root: SnapDir,
}

pub(crate) struct SnapDir {
    pub(crate) id: NodeId,
    pub(crate) entries: Vec<(String, SnapEntry)>,
}

pub(crate) enum SnapEntry {
    Clean { kind: Kind, at: Location },
    Dir(SnapDir),
    File { id: NodeId, content: Content },
}

pub(crate) struct Landed {
    pub(crate) generation: u64,
    pub(crate) head: Head,
    pub(crate) base: Head,
    pub(crate) nodes: Vec<LandedNode>,
    pub(crate) chunks: Vec<(ChunkId, Location)>,
    pub(crate) record: CommitRecord,
}

pub(crate) struct LandedNode {
    pub(crate) id: NodeId,
    pub(crate) at: Location,
    pub(crate) file: Option<FileNode>,
}

const GENERATION_ATTEMPTS: u32 = 3;

fn commit<S: Storage + Send + Sync + 'static>(
    view: &DriveView<S>,
    heads: &dyn HeadStore,
    config: &CommitConfig,
    snapshot: Snapshot,
) -> Result<Landed> {
    let started = Instant::now();
    let mut attempt = 1;
    loop {
        match commit_once(view, heads, config, &snapshot, started) {
            Err(Error::OldGeneration) if attempt < GENERATION_ATTEMPTS => {
                attempt += 1;
                let keys = heads.newest_keys(view.drive_id())?;
                tracing::info!(
                    generation = keys.generation(),
                    "the Drive has a new Drive Key Generation; sealing the Commit again"
                );
                view.set_keys(&keys);
            }
            outcome => return outcome,
        }
    }
}

fn commit_once<S: Storage + Send + Sync + 'static>(
    view: &DriveView<S>,
    heads: &dyn HeadStore,
    config: &CommitConfig,
    snapshot: &Snapshot,
    started: Instant,
) -> Result<Landed> {
    let cipher = view.cipher();
    let mut builder = Builder {
        view,
        cipher: &cipher,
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
    let tree = Head { root: locate(root) };
    let load = |at: Location| view.node_for_commit(at);
    let merger = Merger {
        storage: view.storage(),
        cipher: &cipher,
        drive_id: view.drive_id(),
        load: &load,
    };
    let landing = merger.land(heads, snapshot.base, tree, snapshot.expected)?;

    let record = CommitRecord {
        at: SystemTime::now(),
        took: started.elapsed(),
        head: landing.head,
        merges: landing.merges,
        packs: packs.len(),
        pack_bytes: packs.iter().map(|p| p.len()).sum(),
        new_chunks: chunks.len(),
        kept_chunks,
        nodes: nodes.len(),
    };
    Ok(Landed {
        generation: snapshot.generation,
        head: landing.head,
        base: tree,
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

struct Builder<'a, S> {
    view: &'a DriveView<S>,
    cipher: &'a Cipher,
    set: PackSet,
    in_commit: HashMap<ChunkId, PackSlot>,
    nodes: Vec<(NodeId, PackSlot, Option<FileNode>)>,
    chunks: Vec<(ChunkId, PackSlot)>,
    kept_chunks: usize,
}

impl<S: Storage + Send + Sync + 'static> Builder<'_, S> {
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
            self.cipher,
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

    fn file(&mut self, id: NodeId, content: &Content) -> Result<PackSlot> {
        let old = old_chunks(content)?;
        let view = self.view;
        let cipher = self.cipher;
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

/// A changed file's committed Chunks, each marked keepable if its bytes are unchanged. A last
/// Chunk the file grew past is kept only from `MIN_SIZE` up, so appends leave no tiny Chunks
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
