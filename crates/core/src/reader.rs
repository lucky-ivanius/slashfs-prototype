//! The read-only view of a Drive that a mount serves (SPEC §5.4, issue #6).
//!
//! [`DriveReader`] turns a [`Drive`] at one [`Head`] into a tree of numbered nodes that a
//! mount adapter can look up, list and read by node number. It knows nothing about NFS.
//!
//! - **Lazy Manifest.** A folder's node is fetched the first time the folder is looked
//!   into, never before. Listing a folder also fetches the Chunk-list nodes of the files
//!   in it, because their sizes live there, but never any file content. Fetched Manifest
//!   nodes stay in RAM for the life of the reader: a read-only mount sees one fixed Head.
//! - **Read cache.** Decrypted Chunks are kept in an LRU bounded in bytes, keyed by Chunk
//!   ID, so a Chunk shared by two files is cached once. Size it with
//!   [`read_cache_capacity`].
//! - **Read-ahead.** When a file is read sequentially, the next
//!   [`ReaderConfig::read_ahead`] Chunks are fetched in the background.
//! - **Deadline.** Every call waits at most [`ReaderConfig::fetch_timeout`] for 0G and then
//!   fails with [`Error::Timeout`], so a mount can answer `EIO` long before macOS marks the
//!   server "not responding" (about 8 s, ADR-0001).
//!
//! Fetches run on a pool of [`FETCH_WORKERS`] threads, and callers wait on them with a
//! deadline. A fetch a caller is waiting for goes ahead of queued read-ahead. A fetch that finishes after its caller gave up still fills the cache, so a
//! retry is served from RAM. Two callers that want the same item share one fetch. The
//! workers are plain OS threads outside any async runtime, so a [`Storage`] that blocks
//! on its own runtime (the 0G backend) is safe to call from them.
//!
//! Nothing here touches local disk (SPEC §1).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::crypto::{ChunkId, Cipher};
use crate::engine::{Drive, Head};
use crate::error::{Error, Result};
use crate::manifest::{ChunkRef, FileNode, FolderNode, Kind, Location};
use crate::storage::{Storage, TxSeq};

/// A node's number within one reader. Numbers are handed out as folders are first
/// opened, and stay the same for the life of the reader.
pub type NodeId = u64;

/// The Drive's root folder.
pub const ROOT: NodeId = 1;

const MIB: u64 = 1024 * 1024;

/// The smallest read cache, whatever the RAM (SPEC §6).
pub const READ_CACHE_MIN: u64 = 256 * MIB;
/// The largest read cache, whatever the RAM (SPEC §6).
pub const READ_CACHE_MAX: u64 = 2048 * MIB;

/// The read cache size for a Mac with `ram_bytes` of RAM: RAM/8, clamped to
/// 256 MiB–2 GiB (SPEC §5.4).
#[must_use]
pub fn read_cache_capacity(ram_bytes: u64) -> u64 {
    (ram_bytes / 8).clamp(READ_CACHE_MIN, READ_CACHE_MAX)
}

/// How many fetches run at once. Listing a folder of thousands of files queues one fetch
/// per file instead of starting a thread each. On Galileo, a cold read of an 86 MiB video
/// took 21–22 s with 32 workers and no reply ran out of time; with 64 the storage nodes
/// answered slower, and 20–43 reads hit the 4 s deadline.
pub const FETCH_WORKERS: usize = 32;

/// How far past the end of the last read a read may start and still count as sequential.
/// The macOS client keeps several 1 MiB READs in flight, so they can arrive slightly out
/// of order.
const SEQUENTIAL_SLACK: u64 = MIB;

/// Tunables for a [`DriveReader`]. The defaults are SPEC §6's.
#[derive(Debug, Clone, Copy)]
pub struct ReaderConfig {
    /// The read cache's capacity in bytes of decrypted Chunks.
    pub cache_bytes: u64,
    /// How long one call may wait for 0G before failing with [`Error::Timeout`].
    pub fetch_timeout: Duration,
    /// How many Chunks to fetch ahead of a sequential read.
    pub read_ahead: usize,
    /// How many fetches run at once.
    pub fetch_workers: usize,
}

impl Default for ReaderConfig {
    fn default() -> Self {
        Self {
            cache_bytes: READ_CACHE_MIN,
            fetch_timeout: Duration::from_secs(4),
            read_ahead: 4,
            fetch_workers: FETCH_WORKERS,
        }
    }
}

/// Whether a node is a folder or a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A folder.
    Dir,
    /// A regular file.
    File,
}

/// What a mount needs to describe a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attr {
    /// The node's number.
    pub id: NodeId,
    /// Folder or file.
    pub kind: NodeKind,
    /// The file's size in bytes; 0 for folders.
    pub size: u64,
}

/// One child of a folder, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// The child's name.
    pub name: String,
    /// The child's attributes.
    pub attr: Attr,
}

/// A read-only, lazily loaded view of one Drive at one Head. See the module docs.
pub struct DriveReader<S> {
    shared: Arc<Shared<S>>,
}

struct Shared<S> {
    storage: Arc<S>,
    cipher: Cipher,
    config: ReaderConfig,
    tree: Mutex<Tree>,
    /// Decrypted Manifest nodes, by location. Never evicted: they are small, and a
    /// read-only mount only ever sees the nodes of one Head.
    manifest: Mutex<HashMap<Location, Arc<Vec<u8>>>>,
    /// Decrypted Chunks.
    chunks: Mutex<ChunkCache>,
    /// Fetches in flight, by location, so two callers share one fetch.
    fetches: Mutex<HashMap<Location, Arc<Fetch>>>,
    /// The fetch workers' queue.
    queue: Arc<FetchQueue>,
}

impl<S> Drop for Shared<S> {
    fn drop(&mut self) {
        // Every queued job holds the reader, so by now the queue is empty.
        self.queue.close();
    }
}

/// The nodes handed out so far. `nodes[i]` is node `i + 1`.
struct Tree {
    nodes: Vec<Node>,
}

struct Node {
    parent: NodeId,
    name: String,
    kind: NodeKind,
    /// Where the node's Manifest node lives.
    at: Location,
    /// A folder's children, once its node has been fetched.
    children: Option<Arc<[NodeId]>>,
    /// A file's Chunk list, once its node has been fetched.
    file: Option<Arc<FileNode>>,
    /// The end of the furthest read of a file so far, to spot sequential reads.
    read_end: Option<u64>,
}

impl<S: Storage + Send + Sync + 'static> DriveReader<S> {
    /// A reader for `drive` as of `head`. It fetches nothing until it is asked.
    #[must_use]
    pub fn new(storage: Arc<S>, drive: &Drive, head: Head, config: ReaderConfig) -> Self {
        let root = Node {
            parent: ROOT,
            name: String::new(),
            kind: NodeKind::Dir,
            at: head.root,
            children: None,
            file: None,
            read_end: None,
        };
        let queue = Arc::new(FetchQueue::default());
        start_workers(&queue, config.fetch_workers.max(1));
        Self {
            shared: Arc::new(Shared {
                storage,
                cipher: drive.key.cipher(),
                config,
                tree: Mutex::new(Tree { nodes: vec![root] }),
                manifest: Mutex::new(HashMap::new()),
                chunks: Mutex::new(ChunkCache::new(config.cache_bytes)),
                fetches: Mutex::new(HashMap::new()),
                queue,
            }),
        }
    }

    /// The root folder's node number.
    #[must_use]
    pub fn root(&self) -> NodeId {
        ROOT
    }

    /// The folder that holds `id`. The root is its own parent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnknownNode`] if `id` was never handed out.
    pub fn parent(&self, id: NodeId) -> Result<NodeId> {
        let tree = lock(&self.shared.tree);
        Ok(tree.get(id)?.parent)
    }

    /// Finds the child called `name` in folder `dir`, fetching the folder's node if this
    /// is the first look inside it. If the child is a file, its Chunk-list node is fetched
    /// too, so asking for its attributes next needs no network.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] if there is no such child, [`Error::WrongKind`] if
    /// `dir` is a file, [`Error::Timeout`] if 0G did not answer in time, or another
    /// [`Error`] if a node could not be fetched or decrypted.
    pub fn lookup(&self, dir: NodeId, name: &str) -> Result<NodeId> {
        let deadline = self.deadline();
        let children = self.children(dir, deadline)?;
        let found = {
            let tree = lock(&self.shared.tree);
            children
                .iter()
                .copied()
                .find(|&c| tree.nodes[index(c)].name == name)
        };
        let id = found.ok_or_else(|| Error::NotFound(name.to_string()))?;
        self.load_files(&[id], deadline)?;
        Ok(id)
    }

    /// The attributes of node `id`. For a file not yet looked up this fetches its
    /// Chunk-list node.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnknownNode`] for a number never handed out, or the errors of
    /// [`lookup`](Self::lookup) if the file's node cannot be fetched.
    pub fn getattr(&self, id: NodeId) -> Result<Attr> {
        let deadline = self.deadline();
        self.load_files(&[id], deadline)?;
        lock(&self.shared.tree).attr(id)
    }

    /// Lists folder `dir`, ordered by node number. Fetches the folder's node and the
    /// Chunk-list nodes of its files (in parallel), and no file content.
    ///
    /// # Errors
    ///
    /// Same as [`lookup`](Self::lookup), except that it never returns [`Error::NotFound`].
    pub fn list(&self, dir: NodeId) -> Result<Vec<DirEntry>> {
        let deadline = self.deadline();
        let children = self.children(dir, deadline)?;
        self.load_files(&children, deadline)?;
        let tree = lock(&self.shared.tree);
        children
            .iter()
            .map(|&c| {
                Ok(DirEntry {
                    name: tree.nodes[index(c)].name.clone(),
                    attr: tree.attr(c)?,
                })
            })
            .collect()
    }

    /// Reads up to `count` bytes of file `id` from `offset`, and says whether the read
    /// reached the end of the file. Only the Chunks that cover the range are fetched; a
    /// read at or past the end fetches nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongKind`] if `id` is a folder, [`Error::Timeout`] if a Chunk did
    /// not arrive in time, [`Error::Decrypt`] if one failed its integrity check, or
    /// another [`Error`] if it could not be fetched.
    pub fn read(&self, id: NodeId, offset: u64, count: u32) -> Result<(Vec<u8>, bool)> {
        let deadline = self.deadline();
        let (file, holder) = self.file(id, deadline)?;
        if offset >= file.size {
            return Ok((Vec::new(), true));
        }
        let end = file.size.min(offset + u64::from(count));
        let hits = file.chunks_for_range(offset, end - offset)?;
        let wants: Vec<Want> = hits
            .iter()
            .map(|hit| self.chunk(&hit.chunk, holder, Priority::Waited))
            .collect::<Result<_>>()?;
        if self.note_read(id, offset, end) {
            self.read_ahead(&file, holder, end - 1);
        }

        let mut out = Vec::with_capacity((end - offset) as usize);
        for (hit, want) in hits.iter().zip(wants) {
            let plain = want.wait(deadline, self.shared.config.fetch_timeout)?;
            let start = hit.skip as usize;
            out.extend_from_slice(&plain[start..start + hit.take as usize]);
        }
        Ok((out, end == file.size))
    }

    /// Records a read of `[offset, end)` of file `id` and says whether it continued the
    /// file's previous read, which is what triggers read-ahead.
    fn note_read(&self, id: NodeId, offset: u64, end: u64) -> bool {
        let mut tree = lock(&self.shared.tree);
        let node = &mut tree.nodes[index(id)];
        let prev = node.read_end;
        let sequential = prev.is_some_and(|e| offset >= e && offset - e <= SEQUENTIAL_SLACK);
        // A read just behind the furthest one is one of the client's parallel READs
        // arriving out of order; it does not move the furthest end back.
        let near = prev.is_some_and(|e| offset.abs_diff(e) <= SEQUENTIAL_SLACK);
        node.read_end = Some(match prev {
            Some(e) if near => e.max(end),
            _ => end,
        });
        sequential
    }

    /// Starts background fetches of the Chunks after the one holding byte `last` of
    /// `file`. Chunks already cached or in flight are left alone.
    fn read_ahead(&self, file: &FileNode, holder: TxSeq, last: u64) {
        let mut start = 0;
        let Some(at) = file.chunks.iter().position(|c| {
            start += c.plain_len;
            last < start
        }) else {
            return;
        };
        for chunk in file
            .chunks
            .iter()
            .skip(at + 1)
            .take(self.shared.config.read_ahead)
        {
            // Nobody waits for these; a failed fetch is retried by the read that needs it.
            let _ = self.chunk(chunk, holder, Priority::Ahead);
        }
    }

    /// File `id`'s Chunk list and the Pack it was read from, which its Chunk references
    /// count from.
    fn file(&self, id: NodeId, deadline: Instant) -> Result<(Arc<FileNode>, TxSeq)> {
        self.load_files(&[id], deadline)?;
        let tree = lock(&self.shared.tree);
        let node = tree.get(id)?;
        match &node.file {
            Some(file) => Ok((Arc::clone(file), node.at.tx_seq)),
            None => Err(Error::WrongKind {
                expected: "file",
                path: node.name.clone(),
            }),
        }
    }

    /// A decrypted Chunk, from the read cache or from a (possibly shared) fetch.
    fn chunk(&self, chunk: &ChunkRef, holder: TxSeq, priority: Priority) -> Result<Want> {
        let at = chunk.location.resolve(holder)?;
        let id = ChunkId::from_bytes(chunk.id);
        Ok(self.want(
            at,
            priority,
            move |shared| lock(&shared.chunks).get(&id),
            move |shared, sealed| {
                let plain = Arc::new(shared.cipher.open_chunk(&sealed)?);
                lock(&shared.chunks).insert(id, Arc::clone(&plain));
                Ok(plain)
            },
        ))
    }

    fn deadline(&self) -> Instant {
        Instant::now() + self.shared.config.fetch_timeout
    }

    /// The children of folder `dir`, fetching its node on first use.
    fn children(&self, dir: NodeId, deadline: Instant) -> Result<Arc<[NodeId]>> {
        let at = {
            let tree = lock(&self.shared.tree);
            let node = tree.get(dir)?;
            if node.kind != NodeKind::Dir {
                return Err(Error::WrongKind {
                    expected: "directory",
                    path: node.name.clone(),
                });
            }
            if let Some(children) = &node.children {
                return Ok(Arc::clone(children));
            }
            node.at
        };
        let plain = self
            .manifest_node(at)
            .wait(deadline, self.shared.config.fetch_timeout)?;
        let folder = FolderNode::decode(&plain)?;

        let mut tree = lock(&self.shared.tree);
        if let Some(children) = &tree.nodes[index(dir)].children {
            // Another caller installed it while this one was fetching.
            return Ok(Arc::clone(children));
        }
        let mut ids = Vec::with_capacity(folder.entries.len());
        for entry in folder.entries {
            let child_at = entry.node.resolve(at.tx_seq)?;
            tree.nodes.push(Node {
                parent: dir,
                name: entry.name,
                kind: match entry.kind {
                    Kind::Dir => NodeKind::Dir,
                    Kind::File => NodeKind::File,
                },
                at: child_at,
                children: None,
                file: None,
                read_end: None,
            });
            ids.push(tree.nodes.len() as NodeId);
        }
        let ids: Arc<[NodeId]> = ids.into();
        tree.nodes[index(dir)].children = Some(Arc::clone(&ids));
        Ok(ids)
    }

    /// Makes sure every file among `ids` has its Chunk-list node loaded. Folders are
    /// skipped. All missing nodes are fetched at once and share one deadline.
    fn load_files(&self, ids: &[NodeId], deadline: Instant) -> Result<()> {
        let missing: Vec<(NodeId, Location)> = {
            let tree = lock(&self.shared.tree);
            let mut missing = Vec::new();
            for &id in ids {
                let node = tree.get(id)?;
                if node.kind == NodeKind::File && node.file.is_none() {
                    missing.push((id, node.at));
                }
            }
            missing
        };
        let pending: Vec<_> = missing
            .into_iter()
            .map(|(id, at)| (id, self.manifest_node(at)))
            .collect();
        for (id, want) in pending {
            let file = Arc::new(FileNode::decode(
                &want.wait(deadline, self.shared.config.fetch_timeout)?,
            )?);
            let mut tree = lock(&self.shared.tree);
            tree.nodes[index(id)].file.get_or_insert(file);
        }
        Ok(())
    }

    /// The decrypted Manifest node at `at`, from RAM or from a (possibly shared) fetch.
    fn manifest_node(&self, at: Location) -> Want {
        self.want(
            at,
            Priority::Waited,
            |shared| lock(&shared.manifest).get(&at).cloned(),
            move |shared, sealed| {
                let plain = Arc::new(shared.cipher.open_manifest(&sealed)?);
                lock(&shared.manifest).insert(at, Arc::clone(&plain));
                Ok(plain)
            },
        )
    }

    /// The item at `at`: from RAM if `cached` finds it, else from the fetch already in
    /// flight for it, else from a new fetch. A new fetch reads `at` on a worker, then
    /// `open` decrypts the bytes and caches them. A caller who will wait moves a queued
    /// read-ahead fetch of the same item to the front.
    fn want(
        &self,
        at: Location,
        priority: Priority,
        cached: impl Fn(&Shared<S>) -> Option<Arc<Vec<u8>>>,
        open: impl FnOnce(&Shared<S>, Vec<u8>) -> Result<Arc<Vec<u8>>> + Send + 'static,
    ) -> Want {
        // Check the cache under the in-flight lock: a finishing fetch caches its result
        // before it leaves the in-flight map, so one of the two always finds it.
        let mut fetches = lock(&self.shared.fetches);
        if let Some(bytes) = cached(&self.shared) {
            return Want::Ready(bytes);
        }
        if let Some(fetch) = fetches.get(&at) {
            if priority == Priority::Waited {
                self.shared.queue.promote(at);
            }
            return Want::Wait(Arc::clone(fetch));
        }
        let fetch = Arc::new(Fetch::default());
        fetches.insert(at, Arc::clone(&fetch));
        drop(fetches);

        let shared = Arc::clone(&self.shared);
        let worker = Arc::clone(&fetch);
        let job: Job = Box::new(move || {
            let outcome = shared
                .storage
                .read_range(at.tx_seq, at.offset, at.length)
                .and_then(|sealed| open(&shared, sealed))
                .map_err(|e| Failure::from_error(&e));
            lock(&shared.fetches).remove(&at);
            worker.publish(outcome);
        });
        self.shared.queue.push(at, job, priority);
        Want::Wait(fetch)
    }
}

impl Tree {
    fn get(&self, id: NodeId) -> Result<&Node> {
        id.checked_sub(1)
            .and_then(|i| self.nodes.get(i as usize))
            .ok_or(Error::UnknownNode(id))
    }

    /// A node's attributes. A file's Chunk list must already be loaded.
    fn attr(&self, id: NodeId) -> Result<Attr> {
        let node = self.get(id)?;
        let size = match node.kind {
            NodeKind::Dir => 0,
            NodeKind::File => node.file.as_ref().map_or(0, |f| f.size),
        };
        Ok(Attr {
            id,
            kind: node.kind,
            size,
        })
    }
}

/// The index into [`Tree::nodes`] of a node number already checked to exist.
fn index(id: NodeId) -> usize {
    (id - 1) as usize
}

// --- Fetches ------------------------------------------------------------------

/// Whether a caller is waiting for a fetch, or it is read-ahead nobody waits for yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Priority {
    Waited,
    Ahead,
}

/// One fetch for a worker to run.
type Job = Box<dyn FnOnce() + Send>;

/// The fetch workers' two queues. Workers take waited-for fetches first, so a read never
/// queues behind read-ahead.
#[derive(Default)]
struct FetchQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

#[derive(Default)]
struct QueueState {
    waited: VecDeque<(Location, Job)>,
    ahead: VecDeque<(Location, Job)>,
    closed: bool,
}

impl FetchQueue {
    fn push(&self, at: Location, job: Job, priority: Priority) {
        let mut state = lock(&self.state);
        match priority {
            Priority::Waited => state.waited.push_back((at, job)),
            Priority::Ahead => state.ahead.push_back((at, job)),
        }
        self.ready.notify_one();
    }

    /// Moves a queued read-ahead fetch to the waited-for queue, if it has not started.
    fn promote(&self, at: Location) {
        let mut state = lock(&self.state);
        if let Some(i) = state.ahead.iter().position(|(queued, _)| *queued == at)
            && let Some(entry) = state.ahead.remove(i)
        {
            state.waited.push_back(entry);
        }
    }

    /// The next job, waiting for one; `None` once the queue is closed.
    fn next(&self) -> Option<Job> {
        let mut state = lock(&self.state);
        loop {
            if let Some((_, job)) = state.waited.pop_front().or_else(|| state.ahead.pop_front()) {
                return Some(job);
            }
            if state.closed {
                return None;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn close(&self) {
        lock(&self.state).closed = true;
        self.ready.notify_all();
    }
}

/// Starts `count` fetch workers on `queue`. They stop when it is closed.
fn start_workers(queue: &Arc<FetchQueue>, count: usize) {
    for _ in 0..count {
        let queue = Arc::clone(queue);
        // A worker that fails to start leaves the others to do the work.
        let _ = std::thread::Builder::new()
            .name("slashfs-fetch".to_string())
            .spawn(move || {
                while let Some(job) = queue.next() {
                    job();
                }
            });
    }
}

/// Something a caller is about to have: ready now, or after a fetch finishes.
enum Want {
    Ready(Arc<Vec<u8>>),
    Wait(Arc<Fetch>),
}

impl Want {
    /// The bytes, waiting for the fetch until `deadline` at most (see [`Fetch::wait`]).
    fn wait(self, deadline: Instant, patience: Duration) -> Result<Arc<Vec<u8>>> {
        match self {
            Self::Ready(bytes) => Ok(bytes),
            Self::Wait(fetch) => fetch.wait(deadline, patience),
        }
    }
}

/// One fetch in flight. Its outcome is published once, to every waiter.
#[derive(Default)]
struct Fetch {
    outcome: Mutex<Option<Outcome>>,
    done: Condvar,
    /// When a caller last gave up waiting for this fetch.
    gave_up_at: Mutex<Option<Instant>>,
}

type Outcome = std::result::Result<Arc<Vec<u8>>, Failure>;

/// Why a fetch failed, in a form every waiter can turn back into an [`Error`].
#[derive(Clone)]
enum Failure {
    Decrypt,
    Other(String),
}

impl Failure {
    fn from_error(err: &Error) -> Self {
        match err {
            Error::Decrypt => Self::Decrypt,
            other => Self::Other(other.to_string()),
        }
    }

    fn to_error(&self) -> Error {
        match self {
            Self::Decrypt => Error::Decrypt,
            Self::Other(message) => Error::Storage(message.clone()),
        }
    }
}

impl Fetch {
    fn publish(&self, outcome: Outcome) {
        *lock(&self.outcome) = Some(outcome);
        self.done.notify_all();
    }

    /// Waits for the outcome until `deadline`.
    ///
    /// If another caller gave up on this fetch less than `patience` ago, 0G has just been
    /// silent for a whole deadline, so this waits only an eighth of `patience` (in case
    /// the fetch is about to land) instead of a second deadline. The macOS client retries
    /// a failed READ straight away, and a second full wait would double what the app
    /// waits before it sees `EIO`.
    fn wait(&self, deadline: Instant, patience: Duration) -> Result<Arc<Vec<u8>>> {
        let guard = lock(&self.outcome);
        let now = Instant::now();
        let recently_failed =
            lock(&self.gave_up_at).is_some_and(|at| now.saturating_duration_since(at) < patience);
        let mut timeout = deadline.saturating_duration_since(now);
        if recently_failed {
            timeout = timeout.min(patience / 8);
        }
        let (guard, _) = self
            .done
            .wait_timeout_while(guard, timeout, |o| o.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        match &*guard {
            Some(Ok(bytes)) => Ok(Arc::clone(bytes)),
            Some(Err(failure)) => Err(failure.to_error()),
            None => {
                if !recently_failed {
                    *lock(&self.gave_up_at) = Some(Instant::now());
                }
                Err(Error::Timeout)
            }
        }
    }
}

// --- Read cache -------------------------------------------------------------

/// An LRU of decrypted Chunks, bounded by the bytes it holds.
struct ChunkCache {
    capacity: u64,
    used: u64,
    tick: u64,
    entries: HashMap<ChunkId, (Arc<Vec<u8>>, u64)>,
    /// Entries by last use, oldest first.
    by_use: BTreeMap<u64, ChunkId>,
}

impl ChunkCache {
    fn new(capacity: u64) -> Self {
        Self {
            capacity,
            used: 0,
            tick: 0,
            entries: HashMap::new(),
            by_use: BTreeMap::new(),
        }
    }

    /// The Chunk with this ID, marking it most recently used.
    fn get(&mut self, id: &ChunkId) -> Option<Arc<Vec<u8>>> {
        self.tick += 1;
        let (plain, used_at) = self.entries.get_mut(id)?;
        self.by_use.remove(used_at);
        *used_at = self.tick;
        self.by_use.insert(self.tick, *id);
        Some(Arc::clone(plain))
    }

    /// Caches a Chunk, evicting the least recently used ones to make room. A Chunk larger
    /// than the whole cache is not cached.
    fn insert(&mut self, id: ChunkId, plain: Arc<Vec<u8>>) {
        let size = plain.len() as u64;
        if size > self.capacity || self.entries.contains_key(&id) {
            return;
        }
        while self.used + size > self.capacity {
            let Some((_, oldest)) = self.by_use.pop_first() else {
                break;
            };
            if let Some((evicted, _)) = self.entries.remove(&oldest) {
                self.used -= evicted.len() as u64;
            }
        }
        self.tick += 1;
        self.used += size;
        self.entries.insert(id, (plain, self.tick));
        self.by_use.insert(self.tick, id);
    }
}

/// Locks a mutex, carrying on if another thread panicked while holding it. Every map
/// here is a cache or is updated in one step, so it is never left half-changed.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * MIB;

    #[test]
    fn the_read_cache_is_an_eighth_of_ram() {
        assert_eq!(read_cache_capacity(8 * GIB), GIB);
        assert_eq!(read_cache_capacity(12 * GIB), 1536 * MIB);
    }

    #[test]
    fn the_read_cache_never_drops_below_256_mib() {
        assert_eq!(read_cache_capacity(GIB), 256 * MIB);
        assert_eq!(read_cache_capacity(0), 256 * MIB);
    }

    #[test]
    fn the_read_cache_never_grows_past_2_gib() {
        assert_eq!(read_cache_capacity(64 * GIB), 2 * GIB);
    }
}
