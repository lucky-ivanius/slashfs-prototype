//! The live view of a Drive that a mount serves (SPEC §5.4, §5.5).
//!
//! [`DriveView`] turns a [`Drive`] into a tree of numbered nodes that a mount adapter can
//! look up, list, read and change by node number. It knows nothing about NFS or FUSE.
//! [`without_attached_appledouble`] is what every mount's folder listing shows of it
//! (ADR-0010).
//!
//! Reading (SPEC §5.4):
//!
//! - **Lazy Manifest.** A folder's node is fetched the first time the folder is looked
//!   into, never before. Listing a folder also fetches the Chunk-list nodes of the files
//!   in it, because their sizes live there, but never any file content.
//! - **Read cache.** Decrypted Chunks are kept in an LRU bounded in bytes, keyed by Chunk
//!   ID. Size it with [`read_cache_capacity`].
//! - **Read-ahead.** When a file is read sequentially, the next
//!   [`ReaderConfig::read_ahead`] Chunks are fetched in the background.
//! - **Deadline.** Every call waits at most [`ReaderConfig::fetch_timeout`] for 0G and then
//!   fails with [`Error::Timeout`], so a mount can answer `EIO` long before macOS marks the
//!   server "not responding" (about 8 s, ADR-0001).
//!
//! Writing (SPEC §5.5, ADR-0005):
//!
//! - **Saved means encrypted in RAM.** A write is sealed under the process's
//!   [`PendingKey`] and returns. Its bytes stay Pending, in RAM only, until a Commit
//!   carries them to 0G. Reads see them straight away.
//! - **Changed paths.** A change marks its node and every folder above it, so a Commit
//!   rewrites only the Manifest nodes on changed paths, and points at the rest where they
//!   already are (SPEC §5.3).
//! - **Commits** run in the background on a [`Committer`](crate::commit::Committer).
//!   Changes carry on while one runs, and collect for the next.
//! - **Several writers.** Other writers may Commit to the Drive at the same time. A Commit
//!   that finds the Head moved is merged with theirs (SPEC §5.6, [`crate::merge`]).
//! - **Live Sync.** The view follows each Head it hears of through
//!   [`follow`](DriveView::follow): every path it has nothing Pending for switches to the
//!   new Head, and node numbers stay the same for paths that are still there (see
//!   [`follow`](self::follow)). Without Live Sync the view keeps showing the Head it started
//!   from, with its own changes and Commits on top.
//!
//! Timestamps live in RAM only, because the Manifest stores none: after a remount every
//! node shows the time the view was made.
//!
//! Nothing here touches local disk (SPEC §1).

mod follow;
mod listing;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::commit::{CommitConfig, Landed, SnapDir, SnapEntry, Snapshot, Status};
use crate::crypto::{ChunkId, Cipher, DriveKeys, PendingKey};
use crate::engine::{Drive, Head};
use crate::error::{Error, Result};
use crate::fetch::{Fetcher, Priority, Want, lock};
use crate::manifest::{FileNode, FolderNode, Kind, Location};
use crate::pending::{Base, Content, Sealed, Span};
use crate::storage::Storage;

pub use listing::{APPLEDOUBLE_PREFIX, without_attached_appledouble};

/// A node's number within one view. Numbers are handed out as folders are first opened
/// and as files and folders are made, and are never reused.
pub type NodeId = u64;

/// The Drive's root folder.
pub const ROOT: NodeId = 1;

const MIB: u64 = 1024 * 1024;

/// The smallest read cache, whatever the RAM (SPEC §6).
pub const READ_CACHE_MIN: u64 = 256 * MIB;
/// The largest read cache, whatever the RAM (SPEC §6).
pub const READ_CACHE_MAX: u64 = 2048 * MIB;

/// The smallest Pending buffer cap, whatever the RAM (SPEC §6). Also its floor under
/// critical memory pressure.
pub const PENDING_CAP_MIN: u64 = 256 * MIB;
/// The largest Pending buffer cap, whatever the RAM (SPEC §6).
pub const PENDING_CAP_MAX: u64 = 1024 * MIB;

/// The longest name a file or folder can have, in bytes of UTF-8.
pub const MAX_NAME_BYTES: usize = 255;

/// The largest file a Drive holds.
pub const MAX_FILE_SIZE: u64 = 128 * 1024 * MIB;

/// How long a Commit waits for 0G to deliver a committed Chunk it has to cut again.
const COMMIT_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// The read cache size for a Mac with `ram_bytes` of RAM: RAM/8, clamped to
/// 256 MiB–2 GiB (SPEC §5.4).
#[must_use]
pub fn read_cache_capacity(ram_bytes: u64) -> u64 {
    (ram_bytes / 8).clamp(READ_CACHE_MIN, READ_CACHE_MAX)
}

/// The Pending buffer cap for a Mac with `ram_bytes` of RAM: RAM/8, clamped to
/// 256 MiB–1 GiB (SPEC §5.5, §6).
#[must_use]
pub fn pending_cap(ram_bytes: u64) -> u64 {
    (ram_bytes / 8).clamp(PENDING_CAP_MIN, PENDING_CAP_MAX)
}

/// How tight the Mac is on memory. macOS reports WARN and CRITICAL; a mount feeds them to
/// [`DriveView::set_memory_pressure`] (SPEC §5.4.6, §5.5.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MemoryPressure {
    /// No pressure: the Pending cap and the read cache have their full size.
    #[default]
    Normal,
    /// WARN: both halve, but stay above their floors.
    Warn,
    /// CRITICAL: both drop to their floors.
    Critical,
}

impl MemoryPressure {
    /// A limit of `full` bytes under this pressure, never below `floor` (or `full`, if
    /// that is smaller).
    fn scale(self, full: u64, floor: u64) -> u64 {
        let floor = floor.min(full);
        match self {
            Self::Normal => full,
            Self::Warn => (full / 2).max(floor),
            Self::Critical => floor,
        }
    }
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

/// Tunables for a [`DriveView`]. The defaults are SPEC §6's.
#[derive(Debug, Clone, Copy)]
pub struct ReaderConfig {
    /// The read cache's capacity in bytes of decrypted Chunks.
    pub cache_bytes: u64,
    /// The least the read cache drops to under memory pressure.
    pub cache_floor: u64,
    /// How many bytes may be Pending at once. A write that would pass it waits until a
    /// Commit frees room (SPEC §5.5.2). Size it with [`pending_cap`].
    pub pending_cap: u64,
    /// The least the Pending cap drops to under memory pressure.
    pub pending_floor: u64,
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
            cache_floor: READ_CACHE_MIN,
            pending_cap: PENDING_CAP_MIN,
            pending_floor: PENDING_CAP_MIN,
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
    /// When the node last changed, as far as this view knows.
    pub mtime: SystemTime,
}

/// One child of a folder, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// The child's name.
    pub name: String,
    /// The child's attributes.
    pub attr: Attr,
}

/// What a Drive's Durable Object says over Live Sync (SPEC §5.6). It says it in the order
/// the Head moved, so a view takes each in the order it was said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// The Head moved to this.
    Moved(Head),
    /// The Head is this now (`None` before the Drive's first Commit). Said when the
    /// connection opens, and when the view asks ([`DriveView::take_head_request`]).
    Current(Option<Head>),
    /// The Drive's Drive Key Generation now, and whether it needs a new one because someone
    /// lost access (ADR-0017). Said when the connection opens, and whenever either
    /// changes. The view has nothing to do with it: whoever holds the Drive's keys fetches
    /// or makes them and hands them to [`DriveView::set_keys`].
    Generation {
        /// The newest generation, from 1.
        generation: u32,
        /// Whether a Member's app should make the next one.
        needed: bool,
    },
    /// The caller was removed from the Drive's Workspace, a Member or an Agent (ADR-0017).
    /// Nothing more comes, and the Drive's mount should unmount and forget its keys.
    Removed,
}

/// A lazily loaded, writable view of one Drive. See the module docs.
pub struct DriveView<S> {
    fetcher: Fetcher<S>,
    drive_id: [u8; 32],
    pending_key: PendingKey,
    config: ReaderConfig,
    /// The timestamp of every node loaded from 0G.
    started: SystemTime,
    state: Mutex<State>,
    /// Signalled on every change and every Commit outcome.
    changed: Condvar,
    /// Every Chunk this view knows is in the Drive, with where it lives, so a Commit does
    /// not upload a Chunk the Drive already holds (ADR-0002).
    known: Mutex<HashMap<ChunkId, Location>>,
    /// Held while a Head heard over Live Sync is being followed, so only one is at a time.
    follow_lock: Mutex<()>,
    /// Whether every change is refused with [`Error::ReadOnly`], as for a read-only Agent.
    read_only: bool,
}

/// The tree and the Commit bookkeeping, under one lock.
struct State {
    /// `nodes[i]` is node `i + 1`; `None` once removed.
    nodes: Vec<Option<Node>>,
    /// Bumped by every change.
    generation: u64,
    /// The Pending plaintext bytes across every file.
    pending_bytes: u64,
    /// How many writes are waiting for room under the Pending cap.
    waiting_writes: usize,
    /// How tight memory is, which scales the Pending cap and the read cache.
    pressure: MemoryPressure,
    /// When something last became Pending.
    last_change: Instant,
    /// The latest Head the view knows the Drive had: the one it started from, the latest it
    /// followed, or where its last Commit moved it.
    head: Option<Head>,
    /// The Manifest the tree is a version of: the Head the view started from or last
    /// followed, or its last Commit's own Manifest. It differs from `head` once a Commit was
    /// merged with another writer's.
    base: Option<Head>,
    commit: CommitState,
    live: LiveSyncState,
}

/// Where the view is with Live Sync.
#[derive(Default)]
struct LiveSyncState {
    /// A Head is being followed, so no Commit may start until it is done.
    following: bool,
    /// Heads that moved are ignored until the Durable Object says what the Head is now. Set
    /// once a Commit ends: a move heard by then may be older than the view's own Commit.
    awaiting_current: bool,
    /// Whether to ask the Durable Object what the Head is now.
    ask: bool,
    /// How many answers saying what the Head is now are still to come: one for each time
    /// the view asked, and the first word of a new connection.
    answers_due: u32,
    /// How many of those were asked for before the latest Commit ended, so may be older
    /// than it. Answers come in the order they were asked for, so these come first.
    stale_answers: u32,
}

#[derive(Default)]
struct CommitState {
    in_flight: bool,
    /// Commit everything Pending as soon as possible, without waiting for idle.
    draining: bool,
    shutdown: bool,
    retry_at: Option<Instant>,
    retry_delay: Option<Duration>,
    last: Option<crate::commit::CommitRecord>,
    last_error: Option<String>,
}

struct Node {
    parent: NodeId,
    name: String,
    /// Where the node's committed Manifest node lives; `None` before its first Commit.
    at: Option<Location>,
    /// For a folder, where the version of it that its unchanged children come from lives:
    /// `at`, while the folder is unchanged, else the folder as of the Head last followed.
    /// `None` for a folder no Head has. Live Sync compares the children with it to tell
    /// which of them this view changed.
    synced: Option<Location>,
    /// The generation of the latest change not yet committed, if any.
    dirty: Option<u64>,
    mtime: SystemTime,
    body: Body,
    /// The end of the furthest read of a file so far, to spot sequential reads.
    read_end: Option<u64>,
}

enum Body {
    /// A folder's children by name, once its node has been fetched.
    Dir(Option<BTreeMap<String, NodeId>>),
    /// A file's content, once its Chunk-list node has been fetched.
    File(Option<FileState>),
}

struct FileState {
    content: Content,
    /// The smallest size the file was cut to since the latest Commit snapshot was taken,
    /// so the bytes past it still read as zeros once that Commit lands.
    cut_since_snapshot: Option<u64>,
}

impl Node {
    fn new(parent: NodeId, name: String, mtime: SystemTime, body: Body) -> Self {
        Self {
            parent,
            name,
            at: None,
            synced: None,
            dirty: None,
            mtime,
            body,
            read_end: None,
        }
    }

    fn kind(&self) -> NodeKind {
        match self.body {
            Body::Dir(_) => NodeKind::Dir,
            Body::File(_) => NodeKind::File,
        }
    }

    /// A child of `parent` not looked into yet, whose committed node is at `at`.
    fn unloaded(parent: NodeId, name: String, kind: Kind, at: Location, mtime: SystemTime) -> Self {
        let body = match kind {
            Kind::Dir => Body::Dir(None),
            Kind::File => Body::File(None),
        };
        let mut node = Self::new(parent, name, mtime, body);
        node.at = Some(at);
        if kind == Kind::Dir {
            node.synced = Some(at);
        }
        node
    }
}

impl<S: Storage + Send + Sync + 'static> DriveView<S> {
    /// A view of `drive` as of `head`, or of an empty Drive if it has no Head yet. It
    /// fetches nothing until it is asked.
    #[must_use]
    pub fn new(storage: Arc<S>, drive: &Drive, head: Option<Head>, config: ReaderConfig) -> Self {
        let started = SystemTime::now();
        let children = if head.is_some() {
            None
        } else {
            Some(BTreeMap::new())
        };
        let mut root = Node::new(ROOT, String::new(), started, Body::Dir(children));
        root.at = head.map(|h| h.root);
        root.synced = root.at;
        Self {
            fetcher: Fetcher::new(
                storage,
                drive.keys.cipher(),
                config.cache_bytes,
                config.fetch_workers,
            ),
            drive_id: drive.id,
            pending_key: PendingKey::generate(),
            config,
            started,
            state: Mutex::new(State {
                nodes: vec![Some(root)],
                generation: 0,
                pending_bytes: 0,
                waiting_writes: 0,
                pressure: MemoryPressure::Normal,
                last_change: Instant::now(),
                head,
                base: head,
                commit: CommitState::default(),
                live: LiveSyncState::default(),
            }),
            changed: Condvar::new(),
            known: Mutex::new(HashMap::new()),
            follow_lock: Mutex::new(()),
            read_only: false,
        }
    }

    /// The same view, refusing every change with [`Error::ReadOnly`], as a read-only Agent's
    /// mount does (ADR-0018). It still follows the Head.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Whether the view refuses every change.
    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Refuses a change to a read-only view.
    fn check_writable(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        Ok(())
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
    /// Returns [`Error::UnknownNode`] if `id` was never handed out or was removed.
    pub fn parent(&self, id: NodeId) -> Result<NodeId> {
        Ok(lock(&self.state).node(id)?.parent)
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
        self.load_dir(dir, deadline)?;
        let id = lock(&self.state)
            .children(dir)?
            .get(name)
            .copied()
            .ok_or_else(|| Error::NotFound(name.to_string()))?;
        self.load_files(&[id], deadline)?;
        Ok(id)
    }

    /// The attributes of node `id`. For a file not yet looked up this fetches its
    /// Chunk-list node.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnknownNode`] for a number never handed out or removed, or the
    /// errors of [`lookup`](Self::lookup) if the file's node cannot be fetched.
    pub fn getattr(&self, id: NodeId) -> Result<Attr> {
        self.load_files(&[id], self.deadline())?;
        lock(&self.state).attr(id)
    }

    /// Lists folder `dir`, ordered by node number. Fetches the folder's node and the
    /// Chunk-list nodes of its files (in parallel), and no file content.
    ///
    /// # Errors
    ///
    /// Same as [`lookup`](Self::lookup), except that it never returns [`Error::NotFound`].
    pub fn list(&self, dir: NodeId) -> Result<Vec<DirEntry>> {
        let deadline = self.deadline();
        self.load_dir(dir, deadline)?;
        let mut ids: Vec<NodeId> = lock(&self.state).children(dir)?.values().copied().collect();
        ids.sort_unstable();
        self.load_files(&ids, deadline)?;
        let state = lock(&self.state);
        ids.iter()
            // A child removed since the listing started is left out.
            .filter_map(|&id| {
                let node = state.node(id).ok()?;
                Some(state.attr(id).map(|attr| DirEntry {
                    name: node.name.clone(),
                    attr,
                }))
            })
            .collect()
    }

    /// Reads up to `count` bytes of file `id` from `offset`, and says whether the read
    /// reached the end of the file. Pending bytes come from RAM; only the committed Chunks
    /// that cover the rest of the range are fetched. A read at or past the end fetches
    /// nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongKind`] if `id` is a folder, [`Error::Timeout`] if a Chunk did
    /// not arrive in time, [`Error::Decrypt`] if one failed its integrity check, or
    /// another [`Error`] if it could not be fetched.
    pub fn read(&self, id: NodeId, offset: u64, count: u32) -> Result<(Vec<u8>, bool)> {
        let deadline = self.deadline();
        self.load_files(&[id], deadline)?;
        let (content, end) = {
            let state = lock(&self.state);
            let file = state.file(id)?;
            let size = file.content.size;
            if offset >= size {
                return Ok((Vec::new(), true));
            }
            let end = size.min(offset.saturating_add(u64::from(count)));
            (file.content.slice(offset, end), end)
        };
        let parts = self.plan(&content, offset, end, Priority::Waited)?;
        if self.note_read(id, offset, end)
            && let Some(base) = &content.base
        {
            self.read_ahead(base, end - 1);
        }
        let bytes = assemble(parts, end - offset, deadline, self.config.fetch_timeout)?;
        Ok((bytes, end == content.size))
    }

    /// Writes `data` into file `id` at `offset`, growing the file if it reaches past the
    /// end. Returns once the bytes are sealed in RAM; they are then Pending.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongKind`] if `id` is a folder, [`Error::TooLarge`] if the file
    /// would pass [`MAX_FILE_SIZE`], [`Error::ReadOnly`] if the view is read-only, or the
    /// errors of [`getattr`](Self::getattr).
    pub fn write(&self, id: NodeId, offset: u64, data: &[u8]) -> Result<Attr> {
        self.check_writable()?;
        let end = offset
            .checked_add(data.len() as u64)
            .filter(|&end| end <= MAX_FILE_SIZE)
            .ok_or(Error::TooLarge)?;
        self.load_files(&[id], self.deadline())?;
        if data.is_empty() {
            return lock(&self.state).attr(id);
        }
        // Encrypt before taking the lock, so other calls do not wait on it.
        let sealed = Sealed::new(&self.pending_key, data)?;
        let state = self.wait_for_room(data.len() as u64)?;
        self.change_locked(state, |state, generation| {
            let file = state.file_mut(id)?;
            let before = file.content.overlay.bytes();
            file.content
                .overlay
                .write(&self.pending_key, offset, sealed, generation)?;
            file.content.size = file.content.size.max(end);
            let after = file.content.overlay.bytes();
            state.pending_bytes = (state.pending_bytes + after).saturating_sub(before);
            state.node_mut(id)?.mtime = SystemTime::now();
            state.touch(id, generation);
            state.attr(id)
        })
    }

    /// Changes the size of file `id` (cutting it short or growing it with zeros), its
    /// modification time, or both. A folder takes only a time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongKind`] if a size is given for a folder, [`Error::TooLarge`]
    /// if the size is past [`MAX_FILE_SIZE`], or the errors of [`getattr`](Self::getattr).
    pub fn set_attr(
        &self,
        id: NodeId,
        size: Option<u64>,
        mtime: Option<SystemTime>,
    ) -> Result<Attr> {
        self.check_writable()?;
        if size.is_some_and(|size| size > MAX_FILE_SIZE) {
            return Err(Error::TooLarge);
        }
        self.load_files(&[id], self.deadline())?;
        self.change(|state, generation| {
            if let Some(size) = size {
                let file = state.file_mut(id)?;
                let old = file.content.size;
                if size != old {
                    let before = file.content.overlay.bytes();
                    if size < old {
                        file.content.overlay.truncate(&self.pending_key, size)?;
                        file.content.base_len = file.content.base_len.min(size);
                        file.cut_since_snapshot =
                            Some(file.cut_since_snapshot.map_or(size, |cut| cut.min(size)));
                    }
                    file.content.size = size;
                    let after = file.content.overlay.bytes();
                    state.pending_bytes = (state.pending_bytes + after).saturating_sub(before);
                    state.node_mut(id)?.mtime = SystemTime::now();
                    state.touch(id, generation);
                }
            }
            if let Some(mtime) = mtime {
                state.node_mut(id)?.mtime = mtime;
            }
            state.attr(id)
        })
    }

    /// Makes an empty file called `name` in folder `dir`. If a file of that name exists,
    /// `exclusive` makes that an error; otherwise the existing file is returned as it is.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exists`] if the name is taken (by a folder, or by a file when
    /// `exclusive`), [`Error::InvalidName`] or [`Error::NameTooLong`] for a bad name, or
    /// the errors of [`lookup`](Self::lookup).
    pub fn create_file(&self, dir: NodeId, name: &str, exclusive: bool) -> Result<Attr> {
        self.check_writable()?;
        check_name(name)?;
        let deadline = self.deadline();
        self.load_dir(dir, deadline)?;
        let existing = {
            let state = lock(&self.state);
            match state.children(dir)?.get(name) {
                Some(&id) => Some((id, state.node(id)?.kind())),
                None => None,
            }
        };
        if let Some((id, kind)) = existing {
            if exclusive || kind == NodeKind::Dir {
                return Err(Error::Exists(name.to_string()));
            }
            return self.getattr(id);
        }
        let body = Body::File(Some(FileState {
            content: Content::default(),
            cut_since_snapshot: None,
        }));
        self.add_child(dir, name, body)
    }

    /// Makes an empty folder called `name` in folder `dir`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Exists`] if the name is taken, [`Error::InvalidName`] or
    /// [`Error::NameTooLong`] for a bad name, or the errors of [`lookup`](Self::lookup).
    pub fn mkdir(&self, dir: NodeId, name: &str) -> Result<Attr> {
        self.check_writable()?;
        check_name(name)?;
        self.load_dir(dir, self.deadline())?;
        self.add_child(dir, name, Body::Dir(Some(BTreeMap::new())))
    }

    /// Removes the file or empty folder called `name` from folder `dir`. Pending bytes of
    /// a removed file are dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] if there is no such child, [`Error::NotEmpty`] if it
    /// is a folder with children, or the errors of [`lookup`](Self::lookup).
    pub fn remove(&self, dir: NodeId, name: &str) -> Result<()> {
        self.check_writable()?;
        let deadline = self.deadline();
        self.load_dir(dir, deadline)?;
        let (id, kind) = {
            let state = lock(&self.state);
            let id = state
                .children(dir)?
                .get(name)
                .copied()
                .ok_or_else(|| Error::NotFound(name.to_string()))?;
            (id, state.node(id)?.kind())
        };
        if kind == NodeKind::Dir {
            self.load_dir(id, deadline)?;
        }
        self.change(|state, generation| {
            if state.children(dir)?.get(name) != Some(&id) {
                return Err(Error::NotFound(name.to_string()));
            }
            if kind == NodeKind::Dir && !state.children(id)?.is_empty() {
                return Err(Error::NotEmpty(name.to_string()));
            }
            state.children_mut(dir)?.remove(name);
            state.remove_node(id);
            state.node_mut(dir)?.mtime = SystemTime::now();
            state.touch(dir, generation);
            Ok(())
        })
    }

    /// Moves the child called `from` in folder `from_dir` to be called `to` in folder
    /// `to_dir`, replacing a file or an empty folder already there. The moved file or
    /// folder keeps its node number and its content, so a Commit uploads none of it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] if there is no such child, [`Error::InvalidMove`] if a
    /// folder would move into itself, [`Error::WrongKind`] if a file would replace a
    /// folder or the reverse, [`Error::NotEmpty`] if the folder it would replace has
    /// children, [`Error::InvalidName`] or [`Error::NameTooLong`] for a bad new name, or
    /// the errors of [`lookup`](Self::lookup).
    pub fn rename(&self, from_dir: NodeId, from: &str, to_dir: NodeId, to: &str) -> Result<()> {
        self.check_writable()?;
        check_name(to)?;
        let deadline = self.deadline();
        self.load_dir(from_dir, deadline)?;
        self.load_dir(to_dir, deadline)?;
        // A folder about to be replaced has to be loaded to tell whether it is empty.
        let replaced_dir = {
            let state = lock(&self.state);
            match state.children(to_dir)?.get(to) {
                Some(&id) if state.node(id)?.kind() == NodeKind::Dir => Some(id),
                _ => None,
            }
        };
        if let Some(id) = replaced_dir {
            self.load_dir(id, deadline)?;
        }
        self.change(|state, generation| {
            let src = state
                .children(from_dir)?
                .get(from)
                .copied()
                .ok_or_else(|| Error::NotFound(from.to_string()))?;
            if from_dir == to_dir && from == to {
                return Ok(());
            }
            let src_kind = state.node(src)?.kind();
            if src_kind == NodeKind::Dir {
                let mut at = to_dir;
                loop {
                    if at == src {
                        return Err(Error::InvalidMove);
                    }
                    if at == ROOT {
                        break;
                    }
                    at = state.node(at)?.parent;
                }
            }
            let dst = state.children(to_dir)?.get(to).copied();
            if let Some(dst) = dst {
                match (src_kind, state.node(dst)?.kind()) {
                    (NodeKind::File, NodeKind::Dir) => {
                        return Err(Error::WrongKind {
                            expected: "file",
                            path: to.to_string(),
                        });
                    }
                    (NodeKind::Dir, NodeKind::File) => {
                        return Err(Error::WrongKind {
                            expected: "directory",
                            path: to.to_string(),
                        });
                    }
                    (NodeKind::Dir, NodeKind::Dir) if !state.children(dst)?.is_empty() => {
                        return Err(Error::NotEmpty(to.to_string()));
                    }
                    _ => {}
                }
                state.children_mut(to_dir)?.remove(to);
                state.remove_node(dst);
            }
            state.children_mut(from_dir)?.remove(from);
            state.children_mut(to_dir)?.insert(to.to_string(), src);
            let node = state.node_mut(src)?;
            node.parent = to_dir;
            node.name = to.to_string();
            let now = SystemTime::now();
            state.node_mut(from_dir)?.mtime = now;
            state.node_mut(to_dir)?.mtime = now;
            state.touch(from_dir, generation);
            state.touch(to_dir, generation);
            Ok(())
        })
    }

    /// Tells the view how tight memory is. Under WARN the Pending cap and the read cache
    /// halve; under CRITICAL they drop to their floors; back to normal they regain their
    /// full size. The cache evicts at once to fit, while Pending bytes already over a
    /// lowered cap stay (they are the user's unsaved data) and only make later writes
    /// wait until a Commit brings them under it.
    pub fn set_memory_pressure(&self, pressure: MemoryPressure) {
        // Both change under the lock, so two calls at once cannot leave them disagreeing.
        let mut state = lock(&self.state);
        state.pressure = pressure;
        self.fetcher
            .set_cache_capacity(self.cache_capacity_for(pressure));
        drop(state);
        self.changed.notify_all();
    }

    /// How much is Pending, and how Commits are going.
    #[must_use]
    pub fn status(&self) -> Status {
        let state = lock(&self.state);
        Status {
            pending_cap: self.pending_cap_now(&state),
            cache_capacity: self.fetcher.cache_capacity(),
            pending_bytes: state.pending_bytes,
            pending: state.pending(),
            committing: state.commit.in_flight,
            last_commit: state.commit.last.clone(),
            last_error: state.commit.last_error.clone(),
        }
    }

    /// The latest Head the view knows the Drive had: the one it started from, the latest it
    /// followed, or where its last Commit moved it.
    #[must_use]
    pub fn head(&self) -> Option<Head> {
        lock(&self.state).head
    }

    /// Waits until nothing is Pending and no Commit is running, for at most `timeout`.
    /// Returns whether that happened.
    #[must_use]
    pub fn wait_until_committed(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.state);
        loop {
            if !state.pending() && !state.commit.in_flight {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    // --- For the Committer ----------------------------------------------------

    /// Waits until a Commit is due under `config` and returns a snapshot of everything
    /// Pending to Commit. Returns `None` once the view is shut down.
    pub(crate) fn next_snapshot(&self, config: &CommitConfig) -> Option<Result<Snapshot>> {
        let mut state = lock(&self.state);
        loop {
            if state.commit.shutdown {
                return None;
            }
            let now = Instant::now();
            state = match state.commit_due(config, now) {
                Some(due) if due <= now => {
                    state.commit.in_flight = true;
                    return Some(take_snapshot(&mut state));
                }
                Some(due) => {
                    self.changed
                        .wait_timeout(state, due - now)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }

    /// Makes a landed Commit part of the view: committed nodes point at their new
    /// locations, and the Pending bytes the Commit carried are dropped. Changes made since
    /// its snapshot stay Pending.
    pub(crate) fn land(&self, landed: Landed) {
        lock(&self.known).extend(landed.chunks.iter().copied());
        let mut state = lock(&self.state);
        for done in landed.nodes {
            let mut dropped = 0;
            if let Some(Some(node)) = state.nodes.get_mut(index(done.id)) {
                node.at = Some(done.at);
                if matches!(node.body, Body::Dir(_)) {
                    node.synced = Some(done.at);
                }
                let changed_since = node
                    .dirty
                    .is_some_and(|generation| generation > landed.generation);
                if !changed_since {
                    node.dirty = None;
                }
                if let (Some(file_node), Body::File(Some(file))) = (done.file, &mut node.body) {
                    let base = Base {
                        node: Arc::new(file_node),
                        holder: done.at.tx_seq,
                    };
                    if changed_since {
                        dropped = file.content.overlay.keep_newer_than(landed.generation);
                        let cut = file.cut_since_snapshot.unwrap_or(u64::MAX);
                        file.content.base_len = base.node.size.min(cut);
                        file.content.base = Some(base);
                    } else {
                        dropped = file.content.overlay.bytes();
                        file.content = Content::committed(base);
                    }
                    file.cut_since_snapshot = None;
                }
            }
            state.pending_bytes = state.pending_bytes.saturating_sub(dropped);
        }
        state.head = Some(landed.head);
        state.base = Some(landed.base);
        state.live.commit_ended();
        let commit = &mut state.commit;
        commit.in_flight = false;
        commit.last = Some(landed.record);
        commit.last_error = None;
        commit.retry_at = None;
        commit.retry_delay = None;
        drop(state);
        self.changed.notify_all();
    }

    /// Records a failed Commit. Its changes stay Pending, and the next try waits a little
    /// longer each time, up to `config.max_retry`. If other writers kept moving the Head,
    /// the next try merges with the latest Head it heard of.
    pub(crate) fn fail(&self, err: &Error, config: &CommitConfig) {
        let mut state = lock(&self.state);
        if let Error::HeadMoved { current } = err {
            state.head = *current;
        }
        state.live.commit_ended();
        let commit = &mut state.commit;
        commit.in_flight = false;
        commit.last_error = Some(crate::commit::describe(err));
        let delay = commit
            .retry_delay
            .map_or(config.retry, |d| (d * 2).min(config.max_retry));
        commit.retry_delay = Some(delay);
        commit.retry_at = Some(Instant::now() + delay);
        drop(state);
        self.changed.notify_all();
    }

    /// From now on, Commit whatever is Pending straight away.
    pub(crate) fn drain(&self) {
        lock(&self.state).commit.draining = true;
        self.changed.notify_all();
    }

    /// Stops handing out Commit snapshots.
    pub(crate) fn shut_down(&self) {
        lock(&self.state).commit.shutdown = true;
        self.changed.notify_all();
    }

    /// `len` bytes of `content` from `offset`, for a Commit. Committed Chunks it needs
    /// are fetched with a longer deadline than a mount's reads.
    pub(crate) fn read_for_commit(
        &self,
        content: &Content,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>> {
        let deadline = Instant::now() + COMMIT_READ_TIMEOUT;
        let parts = self.plan(content, offset, offset + len, Priority::Waited)?;
        assemble(parts, len, deadline, COMMIT_READ_TIMEOUT)
    }

    /// The plaintext of the Manifest node at `at`, for merging a Commit with another
    /// writer's. It is fetched with a Commit's longer deadline.
    pub(crate) fn node_for_commit(&self, at: Location) -> Result<Arc<Vec<u8>>> {
        let deadline = Instant::now() + COMMIT_READ_TIMEOUT;
        self.fetcher
            .manifest_node(at)
            .wait(deadline, COMMIT_READ_TIMEOUT)
    }

    pub(crate) fn cipher(&self) -> Arc<Cipher> {
        self.fetcher.cipher()
    }

    /// The Drive Key Generation the view seals with now.
    #[must_use]
    pub fn generation(&self) -> u32 {
        self.fetcher.cipher().generation()
    }

    /// Takes the Drive's keys at a newer Drive Key Generation (ADR-0017). Commits from now
    /// on are sealed with them; everything already read stays, as the newest generation
    /// opens all older ones. Keys at the generation the view has, or an older one, change
    /// nothing.
    pub fn set_keys(&self, keys: &DriveKeys) {
        self.fetcher.set_newer_cipher(keys.cipher());
    }

    pub(crate) fn storage(&self) -> &S {
        self.fetcher.storage()
    }

    pub(crate) fn drive_id(&self) -> &[u8; 32] {
        &self.drive_id
    }

    /// Where the Drive already holds Chunk `id`, if this view knows.
    pub(crate) fn known_chunk(&self, id: &ChunkId) -> Option<Location> {
        lock(&self.known).get(id).copied()
    }

    // --- Internals ------------------------------------------------------------

    fn deadline(&self) -> Instant {
        Instant::now() + self.config.fetch_timeout
    }

    /// Runs one change under the lock as generation `generation`, then wakes the Committer.
    fn change<T>(&self, f: impl FnOnce(&mut State, u64) -> Result<T>) -> Result<T> {
        self.change_locked(lock(&self.state), f)
    }

    /// [`change`](Self::change) for a caller that already holds the lock.
    fn change_locked<T>(
        &self,
        mut state: MutexGuard<'_, State>,
        f: impl FnOnce(&mut State, u64) -> Result<T>,
    ) -> Result<T> {
        let generation = state.next_gen();
        let result = f(&mut state, generation);
        drop(state);
        self.changed.notify_all();
        result
    }

    /// The Pending cap under the current memory pressure.
    fn pending_cap_now(&self, state: &State) -> u64 {
        state
            .pressure
            .scale(self.config.pending_cap, self.config.pending_floor)
    }

    /// The read cache size under `pressure`.
    fn cache_capacity_for(&self, pressure: MemoryPressure) -> u64 {
        pressure.scale(self.config.cache_bytes, self.config.cache_floor)
    }

    /// Waits until `len` more bytes fit under the Pending cap, and returns the lock still
    /// held, so the write that follows cannot be beaten to the room. While it waits, a
    /// Commit is due at once, and the wait ends when one lands. An empty buffer always
    /// takes a write, so one bigger than the cap cannot wait forever.
    ///
    /// Offline, Commits keep failing and the wait goes on until the network returns: the
    /// app's `write()` just takes longer (SPEC §5.5.8).
    fn wait_for_room(&self, len: u64) -> Result<MutexGuard<'_, State>> {
        let mut state = lock(&self.state);
        while state.pending_bytes > 0
            && state.pending_bytes.saturating_add(len) > self.pending_cap_now(&state)
        {
            if state.commit.shutdown {
                return Err(Error::WritesStopped);
            }
            // Wake the Committer only for the first waiter. Every waiter shares this
            // condvar, so a notification from each would have them wake one another in a
            // loop for as long as the Commit runs.
            if state.waiting_writes == 0 {
                self.changed.notify_all();
            }
            state.waiting_writes += 1;
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            state.waiting_writes -= 1;
        }
        Ok(state)
    }

    /// Adds a new child to loaded folder `dir`.
    fn add_child(&self, dir: NodeId, name: &str, body: Body) -> Result<Attr> {
        self.change(|state, generation| {
            if state.children(dir)?.contains_key(name) {
                return Err(Error::Exists(name.to_string()));
            }
            let now = SystemTime::now();
            let id = state.push(Node::new(dir, name.to_string(), now, body));
            state.children_mut(dir)?.insert(name.to_string(), id);
            state.node_mut(dir)?.mtime = now;
            state.touch(id, generation);
            state.attr(id)
        })
    }

    /// Records a read of `[offset, end)` of file `id` and says whether it continued the
    /// file's previous read, which is what triggers read-ahead.
    fn note_read(&self, id: NodeId, offset: u64, end: u64) -> bool {
        let mut state = lock(&self.state);
        let Ok(node) = state.node_mut(id) else {
            return false;
        };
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

    /// Starts background fetches of the committed Chunks after the one holding byte
    /// `last`. Chunks already cached or in flight are left alone.
    fn read_ahead(&self, base: &Base, last: u64) {
        let mut start = 0;
        let Some(at) = base.node.chunks.iter().position(|c| {
            start += c.plain_len;
            last < start
        }) else {
            return;
        };
        for chunk in base
            .node
            .chunks
            .iter()
            .skip(at + 1)
            .take(self.config.read_ahead)
        {
            // Nobody waits for these; a failed fetch is retried by the read that needs it.
            if let Ok(location) = chunk.location.resolve(base.holder) {
                let _ =
                    self.fetcher
                        .chunk(ChunkId::from_bytes(chunk.id), location, Priority::Ahead);
            }
        }
    }

    /// What it takes to read `[start, end)` of `content`: Pending bytes, fetches of the
    /// committed Chunks under the rest, and zeros past the base. Fetches start now.
    fn plan(
        &self,
        content: &Content,
        start: u64,
        end: u64,
        priority: Priority,
    ) -> Result<Vec<Part>> {
        let mut parts = Vec::new();
        for span in content.overlay.read(&self.pending_key, start, end)? {
            let (gap_start, gap_end) = match span {
                Span::Data(bytes) => {
                    parts.push(Part::Bytes(bytes));
                    continue;
                }
                Span::Gap { start, end } => (start, end),
            };
            // Under a gap lies the committed base, then zeros past where it was cut.
            let base_end = gap_end.min(content.base_len);
            if gap_start < base_end {
                let base = content
                    .base
                    .as_ref()
                    .ok_or(Error::Internal("a file has a base length but no base"))?;
                for hit in base
                    .node
                    .chunks_for_range(gap_start, base_end - gap_start)?
                {
                    let at = hit.chunk.location.resolve(base.holder)?;
                    parts.push(Part::Chunk {
                        want: self
                            .fetcher
                            .chunk(ChunkId::from_bytes(hit.chunk.id), at, priority),
                        skip: hit.skip,
                        take: hit.take,
                    });
                }
            }
            let zeros_from = gap_start.max(base_end);
            if zeros_from < gap_end {
                parts.push(Part::Zeros(gap_end - zeros_from));
            }
        }
        Ok(parts)
    }

    /// Makes sure folder `dir` has its children loaded, fetching its node on first use.
    fn load_dir(&self, dir: NodeId, deadline: Instant) -> Result<()> {
        loop {
            let at = {
                let state = lock(&self.state);
                let node = state.node(dir)?;
                match &node.body {
                    Body::File(_) => {
                        return Err(Error::WrongKind {
                            expected: "directory",
                            path: node.name.clone(),
                        });
                    }
                    Body::Dir(Some(_)) => return Ok(()),
                    Body::Dir(None) => node
                        .at
                        .ok_or(Error::Internal("an unloaded folder has no location"))?,
                }
            };
            let plain = self
                .fetcher
                .manifest_node(at)
                .wait(deadline, self.config.fetch_timeout)?;
            let folder = FolderNode::decode(&plain)?;
            let entries = folder
                .entries
                .into_iter()
                .map(|entry| Ok((entry.node.resolve(at.tx_seq)?, entry)))
                .collect::<Result<Vec<_>>>()?;

            let mut state = lock(&self.state);
            let node = state.node(dir)?;
            if !matches!(node.body, Body::Dir(None)) {
                // Another caller installed it while this one was fetching.
                return Ok(());
            }
            if node.at != Some(at) {
                // Live Sync moved the folder to another Head's version meanwhile.
                continue;
            }
            let mut children = BTreeMap::new();
            for (child_at, entry) in entries {
                let node =
                    Node::unloaded(dir, entry.name.clone(), entry.kind, child_at, self.started);
                children.insert(entry.name, state.push(node));
            }
            state.node_mut(dir)?.body = Body::Dir(Some(children));
            return Ok(());
        }
    }

    /// Makes sure every file among `ids` has its Chunk-list node loaded. Folders are
    /// skipped. All missing nodes are fetched at once and share one deadline.
    fn load_files(&self, ids: &[NodeId], deadline: Instant) -> Result<()> {
        loop {
            let missing: Vec<(NodeId, Location)> = {
                let state = lock(&self.state);
                let mut missing = Vec::new();
                for &id in ids {
                    let node = state.node(id)?;
                    if let Body::File(None) = node.body {
                        let at = node
                            .at
                            .ok_or(Error::Internal("an unloaded file has no location"))?;
                        missing.push((id, at));
                    }
                }
                missing
            };
            if missing.is_empty() {
                return Ok(());
            }
            let wants: Vec<_> = missing
                .into_iter()
                .map(|(id, at)| (id, at, self.fetcher.manifest_node(at)))
                .collect();
            for (id, at, want) in wants {
                let file = FileNode::decode(&want.wait(deadline, self.config.fetch_timeout)?)?;
                self.learn_chunks(&file, at)?;
                let mut state = lock(&self.state);
                // A file Live Sync moved to another location meanwhile is fetched again.
                if let Ok(node) = state.node_mut(id)
                    && node.at == Some(at)
                    && let Body::File(slot @ None) = &mut node.body
                {
                    *slot = Some(FileState {
                        content: Content::committed(Base {
                            node: Arc::new(file),
                            holder: at.tx_seq,
                        }),
                        cut_since_snapshot: None,
                    });
                }
            }
        }
    }

    /// Notes every Chunk of a committed file node read from `at`, for dedup.
    fn learn_chunks(&self, file: &FileNode, at: Location) -> Result<()> {
        let chunks = file
            .chunks
            .iter()
            .map(|c| Ok((ChunkId::from_bytes(c.id), c.location.resolve(at.tx_seq)?)))
            .collect::<Result<Vec<_>>>()?;
        let mut known = lock(&self.known);
        for (id, location) in chunks {
            known.entry(id).or_insert(location);
        }
        Ok(())
    }
}

/// One piece of a read, in order.
enum Part {
    Bytes(Vec<u8>),
    Zeros(u64),
    Chunk { want: Want, skip: u64, take: u64 },
}

/// Puts the `len` bytes of a read together, waiting for its fetches until `deadline`.
fn assemble(parts: Vec<Part>, len: u64, deadline: Instant, patience: Duration) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len as usize);
    for part in parts {
        match part {
            Part::Bytes(bytes) => out.extend_from_slice(&bytes),
            Part::Zeros(n) => out.resize(out.len() + n as usize, 0),
            Part::Chunk { want, skip, take } => {
                let plain = want.wait(deadline, patience)?;
                let start = skip as usize;
                let piece = plain
                    .get(start..start + take as usize)
                    .ok_or(Error::Internal(
                        "a Chunk is shorter than its Chunk list says",
                    ))?;
                out.extend_from_slice(piece);
            }
        }
    }
    Ok(out)
}

/// Checks `name` can name a file or folder.
fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Err(Error::InvalidName(name.to_string()));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(Error::NameTooLong);
    }
    Ok(())
}

impl State {
    fn node(&self, id: NodeId) -> Result<&Node> {
        id.checked_sub(1)
            .and_then(|i| self.nodes.get(i as usize))
            .and_then(Option::as_ref)
            .ok_or(Error::UnknownNode(id))
    }

    fn node_mut(&mut self, id: NodeId) -> Result<&mut Node> {
        id.checked_sub(1)
            .and_then(|i| self.nodes.get_mut(i as usize))
            .and_then(Option::as_mut)
            .ok_or(Error::UnknownNode(id))
    }

    /// The children of loaded folder `dir`.
    fn children(&self, dir: NodeId) -> Result<&BTreeMap<String, NodeId>> {
        let node = self.node(dir)?;
        match &node.body {
            Body::Dir(Some(children)) => Ok(children),
            Body::Dir(None) => Err(Error::Internal("folder not loaded")),
            Body::File(_) => Err(Error::WrongKind {
                expected: "directory",
                path: node.name.clone(),
            }),
        }
    }

    fn children_mut(&mut self, dir: NodeId) -> Result<&mut BTreeMap<String, NodeId>> {
        let node = self.node_mut(dir)?;
        match &mut node.body {
            Body::Dir(Some(children)) => Ok(children),
            Body::Dir(None) => Err(Error::Internal("folder not loaded")),
            Body::File(_) => Err(Error::WrongKind {
                expected: "directory",
                path: node.name.clone(),
            }),
        }
    }

    /// The state of loaded file `id`.
    fn file(&self, id: NodeId) -> Result<&FileState> {
        let node = self.node(id)?;
        match &node.body {
            Body::File(Some(file)) => Ok(file),
            Body::File(None) => Err(Error::Internal("file not loaded")),
            Body::Dir(_) => Err(Error::WrongKind {
                expected: "file",
                path: node.name.clone(),
            }),
        }
    }

    fn file_mut(&mut self, id: NodeId) -> Result<&mut FileState> {
        let node = self.node_mut(id)?;
        match &mut node.body {
            Body::File(Some(file)) => Ok(file),
            Body::File(None) => Err(Error::Internal("file not loaded")),
            Body::Dir(_) => Err(Error::WrongKind {
                expected: "file",
                path: node.name.clone(),
            }),
        }
    }

    /// A node's attributes. A file's Chunk list must already be loaded.
    fn attr(&self, id: NodeId) -> Result<Attr> {
        let node = self.node(id)?;
        let size = match &node.body {
            Body::Dir(_) => 0,
            Body::File(file) => file.as_ref().map_or(0, |f| f.content.size),
        };
        Ok(Attr {
            id,
            kind: node.kind(),
            size,
            mtime: node.mtime,
        })
    }

    /// Whether anything is Pending: every change marks the root.
    fn pending(&self) -> bool {
        self.node(ROOT).is_ok_and(|root| root.dirty.is_some())
    }

    fn next_gen(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    /// Marks node `id` and every folder above it as changed by `generation`. Only a
    /// change that leaves something Pending does this, so only such a change restarts
    /// the idle wait before a Commit.
    fn touch(&mut self, mut id: NodeId, generation: u64) {
        self.last_change = Instant::now();
        while let Ok(node) = self.node_mut(id) {
            node.dirty = Some(generation);
            if id == ROOT {
                break;
            }
            id = node.parent;
        }
    }

    fn push(&mut self, node: Node) -> NodeId {
        self.nodes.push(Some(node));
        self.nodes.len() as NodeId
    }

    /// Removes a node, dropping its Pending bytes. Its number is never handed out again.
    fn remove_node(&mut self, id: NodeId) {
        let removed = self.nodes.get_mut(index(id)).and_then(Option::take);
        if let Some(Node {
            body: Body::File(Some(file)),
            ..
        }) = removed
        {
            self.pending_bytes = self
                .pending_bytes
                .saturating_sub(file.content.overlay.bytes());
        }
    }

    /// When the next Commit may start, if one is due at all: once changes have been idle
    /// for `config.idle`, or straight away if enough is Pending or the view is draining,
    /// but never before a failed Commit's retry time. Straight away is `now`, the caller's
    /// clock reading: a fresh reading would lie a little after it, and a caller that waits
    /// for a due time after its `now` would never find the Commit due. On Linux, where the
    /// clock counts nanoseconds, it spun that way for good while draining.
    fn commit_due(&self, config: &CommitConfig, now: Instant) -> Option<Instant> {
        if !self.pending() || self.commit.in_flight || self.live.following {
            return None;
        }
        let earliest = if self.commit.draining
            || self.pending_bytes >= config.max_pending
            || self.waiting_writes > 0
        {
            now
        } else {
            self.last_change + config.idle
        };
        Some(self.commit.retry_at.map_or(earliest, |r| earliest.max(r)))
    }
}

/// The index into [`State::nodes`] of a node number.
fn index(id: NodeId) -> usize {
    id.saturating_sub(1) as usize
}

/// Snapshots everything Pending, as of now, for a Commit.
fn take_snapshot(state: &mut State) -> Result<Snapshot> {
    Ok(Snapshot {
        generation: state.generation,
        base: state.base,
        expected: state.head,
        root: snapshot_dir(state, ROOT)?,
    })
}

/// Snapshots changed folder `id`. Unchanged children are taken as they were committed.
fn snapshot_dir(state: &mut State, id: NodeId) -> Result<SnapDir> {
    let children: Vec<(String, NodeId)> = state
        .children(id)?
        .iter()
        .map(|(name, &child)| (name.clone(), child))
        .collect();
    let mut entries = Vec::with_capacity(children.len());
    for (name, child) in children {
        let node = state.node(child)?;
        let entry = match (node.dirty, node.at, node.kind()) {
            (None, Some(at), NodeKind::Dir) => SnapEntry::Clean {
                kind: Kind::Dir,
                at,
            },
            (None, Some(at), NodeKind::File) => SnapEntry::Clean {
                kind: Kind::File,
                at,
            },
            (_, _, NodeKind::Dir) => SnapEntry::Dir(snapshot_dir(state, child)?),
            (_, _, NodeKind::File) => {
                let file = state.file_mut(child)?;
                file.cut_since_snapshot = None;
                SnapEntry::File {
                    id: child,
                    content: file.content.clone(),
                }
            }
        };
        entries.push((name, entry));
    }
    Ok(SnapDir { id, entries })
}
