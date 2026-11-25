//! Fetching sealed items from 0G for a mounted Drive (SPEC §5.4).
//!
//! A [`Fetcher`] reads Chunks and Manifest nodes on a pool of worker threads, decrypts
//! them, and keeps them in RAM: Manifest nodes for the life of the mount, Chunks in the
//! read cache, an LRU bounded in bytes and keyed by Chunk ID, so a Chunk shared by two
//! files is cached once.
//!
//! Callers wait on a fetch with a deadline. A fetch a caller is waiting for goes ahead of
//! queued read-ahead. A fetch that finishes after its caller gave up still fills the cache,
//! so a retry is served from RAM. Two callers that want the same item share one fetch. The
//! workers are plain OS threads outside any async runtime, so a [`Storage`] that blocks on
//! its own runtime (the 0G backend) is safe to call from them.
//!
//! Nothing here touches local disk (SPEC §1).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use crate::crypto::{ChunkId, Cipher};
use crate::error::{Error, Result};
use crate::manifest::Location;
use crate::storage::Storage;

/// Reads and caches the sealed items of one Drive. Cloning it shares the workers and the
/// caches.
pub(crate) struct Fetcher<S> {
    inner: Arc<Inner<S>>,
}

impl<S> Clone for Fetcher<S> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct Inner<S> {
    storage: Arc<S>,
    /// The Drive's keys now. A new Drive Key Generation replaces them (ADR-0017); the newest
    /// still opens everything an older one sealed, so nothing cached is dropped.
    cipher: RwLock<Arc<Cipher>>,
    /// Decrypted Manifest nodes, by location. Never evicted: they are small, and old
    /// nodes never change.
    manifest: Mutex<HashMap<Location, Arc<Vec<u8>>>>,
    /// Decrypted Chunks.
    chunks: Mutex<ChunkCache>,
    /// Fetches in flight, by location, so two callers share one fetch.
    fetches: Mutex<HashMap<Location, Arc<Fetch>>>,
    /// The fetch workers' queue.
    queue: Arc<FetchQueue>,
}

impl<S> Inner<S> {
    fn cipher(&self) -> Arc<Cipher> {
        Arc::clone(&self.cipher.read().unwrap_or_else(PoisonError::into_inner))
    }
}

impl<S> Drop for Inner<S> {
    fn drop(&mut self) {
        // Every queued job holds the fetcher, so by now the queue is empty.
        self.queue.close();
    }
}

impl<S: Storage + Send + Sync + 'static> Fetcher<S> {
    /// A fetcher reading from `storage` with `workers` threads, caching up to
    /// `cache_bytes` of decrypted Chunks.
    pub(crate) fn new(storage: Arc<S>, cipher: Cipher, cache_bytes: u64, workers: usize) -> Self {
        let queue = Arc::new(FetchQueue::default());
        start_workers(&queue, workers.max(1));
        Self {
            inner: Arc::new(Inner {
                storage,
                cipher: RwLock::new(Arc::new(cipher)),
                manifest: Mutex::new(HashMap::new()),
                chunks: Mutex::new(ChunkCache::new(cache_bytes)),
                fetches: Mutex::new(HashMap::new()),
                queue,
            }),
        }
    }

    /// The read cache's capacity in bytes.
    pub(crate) fn cache_capacity(&self) -> u64 {
        lock(&self.inner.chunks).capacity
    }

    /// Resizes the read cache, evicting down to the new size if it shrank.
    pub(crate) fn set_cache_capacity(&self, capacity: u64) {
        lock(&self.inner.chunks).set_capacity(capacity);
    }

    /// The Drive's cipher now.
    pub(crate) fn cipher(&self) -> Arc<Cipher> {
        self.inner.cipher()
    }

    /// Replaces the Drive's cipher with `cipher`, if it is for a newer Drive Key
    /// Generation.
    pub(crate) fn set_newer_cipher(&self, cipher: Cipher) {
        let mut current = self
            .inner
            .cipher
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if cipher.generation() > current.generation() {
            *current = Arc::new(cipher);
        }
    }

    /// The storage the fetcher reads from.
    pub(crate) fn storage(&self) -> &S {
        &self.inner.storage
    }

    /// The decrypted Chunk `id` stored at `at`, from the read cache or from a (possibly
    /// shared) fetch.
    pub(crate) fn chunk(&self, id: ChunkId, at: Location, priority: Priority) -> Want {
        self.want(
            at,
            priority,
            move |inner| lock(&inner.chunks).get(&id),
            move |inner, sealed| {
                let plain = Arc::new(inner.cipher().open_chunk(&sealed)?);
                lock(&inner.chunks).insert(id, Arc::clone(&plain));
                Ok(plain)
            },
        )
    }

    /// The decrypted Manifest node at `at`, from RAM or from a (possibly shared) fetch.
    pub(crate) fn manifest_node(&self, at: Location) -> Want {
        self.want(
            at,
            Priority::Waited,
            |inner| lock(&inner.manifest).get(&at).cloned(),
            move |inner, sealed| {
                let plain = Arc::new(inner.cipher().open_manifest(&sealed)?);
                lock(&inner.manifest).insert(at, Arc::clone(&plain));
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
        cached: impl Fn(&Inner<S>) -> Option<Arc<Vec<u8>>>,
        open: impl FnOnce(&Inner<S>, Vec<u8>) -> Result<Arc<Vec<u8>>> + Send + 'static,
    ) -> Want {
        // Check the cache under the in-flight lock: a finishing fetch caches its result
        // before it leaves the in-flight map, so one of the two always finds it.
        let mut fetches = lock(&self.inner.fetches);
        if let Some(bytes) = cached(&self.inner) {
            return Want::Ready(bytes);
        }
        if let Some(fetch) = fetches.get(&at) {
            if priority == Priority::Waited {
                self.inner.queue.promote(at);
            }
            return Want::Wait(Arc::clone(fetch));
        }
        let fetch = Arc::new(Fetch::default());
        fetches.insert(at, Arc::clone(&fetch));
        drop(fetches);

        let inner = Arc::clone(&self.inner);
        let worker = Arc::clone(&fetch);
        let job: Job = Box::new(move || {
            let outcome = inner
                .storage
                .read_range(at.tx_seq, at.offset, at.length)
                .and_then(|sealed| open(&inner, sealed))
                .map_err(|e| Failure::from_error(&e));
            lock(&inner.fetches).remove(&at);
            worker.publish(outcome);
        });
        self.inner.queue.push(at, job, priority);
        Want::Wait(fetch)
    }
}

/// Whether a caller is waiting for a fetch, or it is read-ahead nobody waits for yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Priority {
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
pub(crate) enum Want {
    Ready(Arc<Vec<u8>>),
    Wait(Arc<Fetch>),
}

impl Want {
    /// The bytes, waiting for the fetch until `deadline` at most (see [`Fetch::wait`]).
    pub(crate) fn wait(self, deadline: Instant, patience: Duration) -> Result<Arc<Vec<u8>>> {
        match self {
            Self::Ready(bytes) => Ok(bytes),
            Self::Wait(fetch) => fetch.wait(deadline, patience),
        }
    }
}

/// One fetch in flight. Its outcome is published once, to every waiter.
#[derive(Default)]
pub(crate) struct Fetch {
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
        self.evict_down_to(self.capacity - size);
        self.tick += 1;
        self.used += size;
        self.entries.insert(id, (plain, self.tick));
        self.by_use.insert(self.tick, id);
    }

    /// Changes the capacity, evicting the least recently used Chunks until what is left
    /// fits.
    fn set_capacity(&mut self, capacity: u64) {
        self.capacity = capacity;
        self.evict_down_to(capacity);
    }

    /// Evicts the least recently used Chunks until at most `limit` bytes are held.
    fn evict_down_to(&mut self, limit: u64) {
        while self.used > limit {
            let Some((_, oldest)) = self.by_use.pop_first() else {
                break;
            };
            if let Some((evicted, _)) = self.entries.remove(&oldest) {
                self.used -= evicted.len() as u64;
            }
        }
    }
}

/// Locks a mutex, carrying on if another thread panicked while holding it. Every map
/// here is a cache or is updated in one step, so it is never left half-changed.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
