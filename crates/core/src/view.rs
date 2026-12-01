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

/// A node's number within one view. Numbers are never reused
pub type NodeId = u64;

pub const ROOT: NodeId = 1;

const MIB: u64 = 1024 * 1024;

pub const READ_CACHE_MIN: u64 = 256 * MIB;
pub const READ_CACHE_MAX: u64 = 2048 * MIB;

pub const PENDING_CAP_MIN: u64 = 256 * MIB;
pub const PENDING_CAP_MAX: u64 = 1024 * MIB;

pub const MAX_NAME_BYTES: usize = 255;

pub const MAX_FILE_SIZE: u64 = 128 * 1024 * MIB;

const COMMIT_READ_TIMEOUT: Duration = Duration::from_secs(60);

#[must_use]
pub fn read_cache_capacity(ram_bytes: u64) -> u64 {
    (ram_bytes / 8).clamp(READ_CACHE_MIN, READ_CACHE_MAX)
}

#[must_use]
pub fn pending_cap(ram_bytes: u64) -> u64 {
    (ram_bytes / 8).clamp(PENDING_CAP_MIN, PENDING_CAP_MAX)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MemoryPressure {
    #[default]
    Normal,
    Warn,
    Critical,
}

impl MemoryPressure {
    fn scale(self, full: u64, floor: u64) -> u64 {
        let floor = floor.min(full);
        match self {
            Self::Normal => full,
            Self::Warn => (full / 2).max(floor),
            Self::Critical => floor,
        }
    }
}

pub const FETCH_WORKERS: usize = 32;

const SEQUENTIAL_SLACK: u64 = MIB;

#[derive(Debug, Clone, Copy)]
pub struct ReaderConfig {
    pub cache_bytes: u64,
    pub cache_floor: u64,
    /// How many bytes may be Pending at once. A write that would pass it waits until a Commit
    /// frees room
    pub pending_cap: u64,
    pub pending_floor: u64,
    pub fetch_timeout: Duration,
    pub read_ahead: usize,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attr {
    pub id: NodeId,
    pub kind: NodeKind,
    pub size: u64,
    pub mtime: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub attr: Attr,
}

/// What a Drive's Durable Object says over Live Sync. After `Removed` nothing more comes,
/// and the mount should unmount and forget its keys
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    Moved(Head),
    Current(Option<Head>),
    Generation { generation: u32, needed: bool },
    Removed,
}

/// A lazily loaded, writable view of one Drive that a mount serves by node number. Writes
/// stay Pending in RAM until a background Commit carries them to 0G
pub struct DriveView<S> {
    fetcher: Fetcher<S>,
    drive_id: [u8; 32],
    pending_key: PendingKey,
    config: ReaderConfig,
    started: SystemTime,
    state: Mutex<State>,
    changed: Condvar,
    known: Mutex<HashMap<ChunkId, Location>>,
    follow_lock: Mutex<()>,
    read_only: bool,
}

struct State {
    nodes: Vec<Option<Node>>,
    generation: u64,
    pending_bytes: u64,
    waiting_writes: usize,
    pressure: MemoryPressure,
    last_change: Instant,
    head: Option<Head>,
    base: Option<Head>,
    commit: CommitState,
    live: LiveSyncState,
}

#[derive(Default)]
struct LiveSyncState {
    following: bool,
    awaiting_current: bool,
    ask: bool,
    answers_due: u32,
    stale_answers: u32,
}

#[derive(Default)]
struct CommitState {
    in_flight: bool,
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
    at: Option<Location>,
    synced: Option<Location>,
    dirty: Option<u64>,
    mtime: SystemTime,
    body: Body,
    read_end: Option<u64>,
}

enum Body {
    Dir(Option<BTreeMap<String, NodeId>>),
    File(Option<FileState>),
}

struct FileState {
    content: Content,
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

    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn check_writable(&self) -> Result<()> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        Ok(())
    }

    #[must_use]
    pub fn root(&self) -> NodeId {
        ROOT
    }

    pub fn parent(&self, id: NodeId) -> Result<NodeId> {
        Ok(lock(&self.state).node(id)?.parent)
    }

    /// Finds child `name` of folder `dir`. Fetches the folder's node on the first look inside,
    /// and a file's Chunk-list node too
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

    pub fn getattr(&self, id: NodeId) -> Result<Attr> {
        self.load_files(&[id], self.deadline())?;
        lock(&self.state).attr(id)
    }

    pub fn list(&self, dir: NodeId) -> Result<Vec<DirEntry>> {
        let deadline = self.deadline();
        self.load_dir(dir, deadline)?;
        let mut ids: Vec<NodeId> = lock(&self.state).children(dir)?.values().copied().collect();
        ids.sort_unstable();
        self.load_files(&ids, deadline)?;
        let state = lock(&self.state);
        ids.iter()
            .filter_map(|&id| {
                let node = state.node(id).ok()?;
                Some(state.attr(id).map(|attr| DirEntry {
                    name: node.name.clone(),
                    attr,
                }))
            })
            .collect()
    }

    /// Reads up to `count` bytes from `offset`, and says whether the read reached the end of
    /// the file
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

    /// Returns once the bytes are sealed in RAM, where they stay Pending until a Commit. Waits
    /// first while the Pending cap is full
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

    /// Makes an empty file. If a file of that name exists, `exclusive` makes that an error;
    /// otherwise that file is returned as it is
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

    pub fn mkdir(&self, dir: NodeId, name: &str) -> Result<Attr> {
        self.check_writable()?;
        check_name(name)?;
        self.load_dir(dir, self.deadline())?;
        self.add_child(dir, name, Body::Dir(Some(BTreeMap::new())))
    }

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

    pub fn rename(&self, from_dir: NodeId, from: &str, to_dir: NodeId, to: &str) -> Result<()> {
        self.check_writable()?;
        check_name(to)?;
        let deadline = self.deadline();
        self.load_dir(from_dir, deadline)?;
        self.load_dir(to_dir, deadline)?;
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

    /// Scales the Pending cap and the read cache to `pressure`. Pending bytes already over a
    /// lowered cap stay, and only make later writes wait
    pub fn set_memory_pressure(&self, pressure: MemoryPressure) {
        let mut state = lock(&self.state);
        state.pressure = pressure;
        self.fetcher
            .set_cache_capacity(self.cache_capacity_for(pressure));
        drop(state);
        self.changed.notify_all();
    }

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

    #[must_use]
    pub fn head(&self) -> Option<Head> {
        lock(&self.state).head
    }

    /// Waits up to `timeout` until nothing is Pending and no Commit runs, and returns whether
    /// that happened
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

    pub(crate) fn drain(&self) {
        lock(&self.state).commit.draining = true;
        self.changed.notify_all();
    }

    pub(crate) fn shut_down(&self) {
        lock(&self.state).commit.shutdown = true;
        self.changed.notify_all();
    }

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

    pub(crate) fn node_for_commit(&self, at: Location) -> Result<Arc<Vec<u8>>> {
        let deadline = Instant::now() + COMMIT_READ_TIMEOUT;
        self.fetcher
            .manifest_node(at)
            .wait(deadline, COMMIT_READ_TIMEOUT)
    }

    pub(crate) fn cipher(&self) -> Arc<Cipher> {
        self.fetcher.cipher()
    }

    #[must_use]
    pub fn generation(&self) -> u32 {
        self.fetcher.cipher().generation()
    }

    /// Takes the Drive's keys at a newer Drive Key Generation for the Commits that follow. Keys
    /// at the current or an older generation change nothing
    pub fn set_keys(&self, keys: &DriveKeys) {
        self.fetcher.set_newer_cipher(keys.cipher());
    }

    pub(crate) fn storage(&self) -> &S {
        self.fetcher.storage()
    }

    pub(crate) fn drive_id(&self) -> &[u8; 32] {
        &self.drive_id
    }

    pub(crate) fn known_chunk(&self, id: &ChunkId) -> Option<Location> {
        lock(&self.known).get(id).copied()
    }

    fn deadline(&self) -> Instant {
        Instant::now() + self.config.fetch_timeout
    }

    fn change<T>(&self, f: impl FnOnce(&mut State, u64) -> Result<T>) -> Result<T> {
        self.change_locked(lock(&self.state), f)
    }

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

    fn pending_cap_now(&self, state: &State) -> u64 {
        state
            .pressure
            .scale(self.config.pending_cap, self.config.pending_floor)
    }

    fn cache_capacity_for(&self, pressure: MemoryPressure) -> u64 {
        pressure.scale(self.config.cache_bytes, self.config.cache_floor)
    }

    /// Waits until `len` more bytes fit under the Pending cap and returns the lock still held.
    /// An empty buffer always takes a write, so a write bigger than the cap can't wait forever
    fn wait_for_room(&self, len: u64) -> Result<MutexGuard<'_, State>> {
        let mut state = lock(&self.state);
        while state.pending_bytes > 0
            && state.pending_bytes.saturating_add(len) > self.pending_cap_now(&state)
        {
            if state.commit.shutdown {
                return Err(Error::WritesStopped);
            }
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

    fn note_read(&self, id: NodeId, offset: u64, end: u64) -> bool {
        let mut state = lock(&self.state);
        let Ok(node) = state.node_mut(id) else {
            return false;
        };
        let prev = node.read_end;
        let sequential = prev.is_some_and(|e| offset >= e && offset - e <= SEQUENTIAL_SLACK);
        let near = prev.is_some_and(|e| offset.abs_diff(e) <= SEQUENTIAL_SLACK);
        node.read_end = Some(match prev {
            Some(e) if near => e.max(end),
            _ => end,
        });
        sequential
    }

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
            if let Ok(location) = chunk.location.resolve(base.holder) {
                let _ =
                    self.fetcher
                        .chunk(ChunkId::from_bytes(chunk.id), location, Priority::Ahead);
            }
        }
    }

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
                return Ok(());
            }
            if node.at != Some(at) {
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

enum Part {
    Bytes(Vec<u8>),
    Zeros(u64),
    Chunk { want: Want, skip: u64, take: u64 },
}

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

    fn pending(&self) -> bool {
        self.node(ROOT).is_ok_and(|root| root.dirty.is_some())
    }

    fn next_gen(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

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

    /// When the next Commit may start, if one is due. A Commit due at once is due at `now`, so
    /// a caller that waits for a time after its `now` doesn't spin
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

fn index(id: NodeId) -> usize {
    id.saturating_sub(1) as usize
}

fn take_snapshot(state: &mut State) -> Result<Snapshot> {
    Ok(Snapshot {
        generation: state.generation,
        base: state.base,
        expected: state.head,
        root: snapshot_dir(state, ROOT)?,
    })
}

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
