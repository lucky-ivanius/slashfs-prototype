use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};

use crate::crypto::{ChunkId, Cipher};
use crate::error::{Error, Result};
use crate::manifest::Location;
use crate::storage::Storage;

/// Reads, decrypts and caches one Drive's sealed items on worker threads. Clones share the
/// workers and the caches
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
    cipher: RwLock<Arc<Cipher>>,
    manifest: Mutex<HashMap<Location, Arc<Vec<u8>>>>,
    chunks: Mutex<ChunkCache>,
    fetches: Mutex<HashMap<Location, Arc<Fetch>>>,
    queue: Arc<FetchQueue>,
}

impl<S> Inner<S> {
    fn cipher(&self) -> Arc<Cipher> {
        Arc::clone(&self.cipher.read().unwrap_or_else(PoisonError::into_inner))
    }
}

impl<S> Drop for Inner<S> {
    fn drop(&mut self) {
        self.queue.close();
    }
}

impl<S: Storage + Send + Sync + 'static> Fetcher<S> {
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

    pub(crate) fn cache_capacity(&self) -> u64 {
        lock(&self.inner.chunks).capacity
    }

    pub(crate) fn set_cache_capacity(&self, capacity: u64) {
        lock(&self.inner.chunks).set_capacity(capacity);
    }

    pub(crate) fn cipher(&self) -> Arc<Cipher> {
        self.inner.cipher()
    }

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

    pub(crate) fn storage(&self) -> &S {
        &self.inner.storage
    }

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

    fn want(
        &self,
        at: Location,
        priority: Priority,
        cached: impl Fn(&Inner<S>) -> Option<Arc<Vec<u8>>>,
        open: impl FnOnce(&Inner<S>, Vec<u8>) -> Result<Arc<Vec<u8>>> + Send + 'static,
    ) -> Want {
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

/// Whether a caller waits for a fetch, or it is read-ahead. Waited-for fetches run first
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Priority {
    Waited,
    Ahead,
}

type Job = Box<dyn FnOnce() + Send>;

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

    fn promote(&self, at: Location) {
        let mut state = lock(&self.state);
        if let Some(i) = state.ahead.iter().position(|(queued, _)| *queued == at)
            && let Some(entry) = state.ahead.remove(i)
        {
            state.waited.push_back(entry);
        }
    }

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

fn start_workers(queue: &Arc<FetchQueue>, count: usize) {
    for _ in 0..count {
        let queue = Arc::clone(queue);
        let _ = std::thread::Builder::new()
            .name("slashfs-fetch".to_string())
            .spawn(move || {
                while let Some(job) = queue.next() {
                    job();
                }
            });
    }
}

pub(crate) enum Want {
    Ready(Arc<Vec<u8>>),
    Wait(Arc<Fetch>),
}

impl Want {
    pub(crate) fn wait(self, deadline: Instant, patience: Duration) -> Result<Arc<Vec<u8>>> {
        match self {
            Self::Ready(bytes) => Ok(bytes),
            Self::Wait(fetch) => fetch.wait(deadline, patience),
        }
    }
}

#[derive(Default)]
pub(crate) struct Fetch {
    outcome: Mutex<Option<Outcome>>,
    done: Condvar,
    gave_up_at: Mutex<Option<Instant>>,
}

type Outcome = std::result::Result<Arc<Vec<u8>>, Failure>;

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

    /// Waits for the outcome until `deadline`. If another caller gave up less than `patience` ago,
    /// it waits only an eighth of `patience`, so a retried READ doesn't double the wait for `EIO`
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

struct ChunkCache {
    capacity: u64,
    used: u64,
    tick: u64,
    entries: HashMap<ChunkId, (Arc<Vec<u8>>, u64)>,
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

    fn get(&mut self, id: &ChunkId) -> Option<Arc<Vec<u8>>> {
        self.tick += 1;
        let (plain, used_at) = self.entries.get_mut(id)?;
        self.by_use.remove(used_at);
        *used_at = self.tick;
        self.by_use.insert(self.tick, *id);
        Some(Arc::clone(plain))
    }

    /// Caches a Chunk, evicting the least recently used ones. A Chunk larger than the whole
    /// cache is not cached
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

    fn set_capacity(&mut self, capacity: u64) {
        self.capacity = capacity;
        self.evict_down_to(capacity);
    }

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

/// Locks a mutex even if poisoned. Every map here is a cache or changes in one step, so it is
/// never left half-changed
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
