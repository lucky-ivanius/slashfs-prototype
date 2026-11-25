//! Tests for the Drive view behind the mount, as it reads (issue #6, SPEC §5.4). They run
//! against the in-RAM fake 0G, wrapped so a test can see every range the reader fetched
//! and can stall the store to simulate a cut network.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use slashfs_core::manifest::{FileNode, FolderNode, Kind, Location};
use slashfs_core::storage::{Storage, TxSeq, fake::FakeStorage};
use slashfs_core::view::{DriveView, FETCH_WORKERS, NodeKind, ReaderConfig};
use slashfs_core::{Drive, Error, Head, SourceDir, seed};

/// A deterministic pseudo-random byte stream, so FastCDC finds several cut points.
fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed | 1;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push((state & 0xff) as u8);
    }
    out
}

/// The fake 0G, plus a log of every range read from it, the most reads that were ever in
/// progress at once, and a switch that stalls reads.
#[derive(Default)]
struct Recording {
    inner: FakeStorage,
    reads: Mutex<Vec<Location>>,
    stalled: Mutex<bool>,
    unstalled: Condvar,
    /// `(in progress now, most ever)`.
    concurrency: Mutex<(usize, usize)>,
    /// How long each read takes, on top of a fixed 2 ms.
    latency: Mutex<Duration>,
}

impl Recording {
    fn most_concurrent_reads(&self) -> usize {
        self.concurrency.lock().unwrap().1
    }

    fn reads(&self) -> Vec<Location> {
        self.reads.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.reads.lock().unwrap().clear();
    }

    fn stall(&self, on: bool) {
        *self.stalled.lock().unwrap() = on;
        self.unstalled.notify_all();
    }
}

impl Storage for Recording {
    fn commit(
        &self,
        drive_id: &[u8; 32],
        packs: &[slashfs_core::pack::Pack],
    ) -> slashfs_core::Result<Vec<TxSeq>> {
        self.inner.commit(drive_id, packs)
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> slashfs_core::Result<Vec<u8>> {
        {
            let mut c = self.concurrency.lock().unwrap();
            c.0 += 1;
            c.1 = c.1.max(c.0);
        }
        let mut stalled = self.stalled.lock().unwrap();
        while *stalled {
            stalled = self.unstalled.wait(stalled).unwrap();
        }
        drop(stalled);
        // Hold the read open briefly, as a network round trip would, so overlapping
        // reads really overlap.
        let latency = *self.latency.lock().unwrap();
        std::thread::sleep(Duration::from_millis(2) + latency);
        self.reads.lock().unwrap().push(Location {
            tx_seq,
            offset,
            length,
        });
        let result = self.inner.read_range(tx_seq, offset, length);
        self.concurrency.lock().unwrap().0 -= 1;
        result
    }
}

/// A Drive with a large file, a small file, an empty file and a sub-folder.
struct Fixture {
    store: Arc<Recording>,
    drive: Drive,
    head: Head,
    big: Vec<u8>,
    small: Vec<u8>,
}

fn fixture() -> Fixture {
    let big = bytes(3, 12 * 1024 * 1024);
    let small = bytes(2, 4_000);
    let mut sub = SourceDir::new();
    sub.insert_file("nested.bin", bytes(4, 300_000));
    let mut root = SourceDir::new();
    root.insert_file("big.bin", big.clone());
    root.insert_file("small.txt", small.clone());
    root.insert_file("empty.dat", Vec::new());
    root.insert_dir("sub", sub);

    let store = Arc::new(Recording::default());
    let drive = Drive::generate();
    let head = seed(store.as_ref(), &drive, &root, None).expect("seed");
    store.clear();
    Fixture {
        store,
        drive,
        head,
        big,
        small,
    }
}

fn reader(f: &Fixture, config: ReaderConfig) -> DriveView<Recording> {
    DriveView::new(Arc::clone(&f.store), &f.drive, Some(f.head), config)
}

/// Every Chunk location in the Drive, in file order per file, read straight from storage.
struct Layout {
    /// Chunk locations of each file, by path.
    files: Vec<(String, Vec<(Location, u64)>)>,
    /// Folder node locations other than the root, by path.
    folders: Vec<(String, Location)>,
}

fn layout(f: &Fixture) -> Layout {
    let cipher = f.drive.keys.cipher();
    let mut out = Layout {
        files: Vec::new(),
        folders: Vec::new(),
    };
    let mut stack = vec![(String::new(), f.head.root)];
    while let Some((path, at)) = stack.pop() {
        let raw = f
            .store
            .inner
            .read_range(at.tx_seq, at.offset, at.length)
            .unwrap();
        let folder = FolderNode::decode(&cipher.open_manifest(&raw).unwrap()).unwrap();
        for entry in folder.entries {
            let child = entry.node.resolve(at.tx_seq).unwrap();
            let child_path = format!("{path}{}", entry.name);
            match entry.kind {
                Kind::Dir => {
                    out.folders.push((child_path.clone(), child));
                    stack.push((format!("{child_path}/"), child));
                }
                Kind::File => {
                    let raw = f
                        .store
                        .inner
                        .read_range(child.tx_seq, child.offset, child.length)
                        .unwrap();
                    let file = FileNode::decode(&cipher.open_manifest(&raw).unwrap()).unwrap();
                    let chunks = file
                        .chunks
                        .iter()
                        .map(|c| (c.location.resolve(child.tx_seq).unwrap(), c.plain_len))
                        .collect();
                    out.files.push((child_path, chunks));
                }
            }
        }
    }
    out
}

impl Layout {
    fn chunks_of(&self, path: &str) -> &[(Location, u64)] {
        &self
            .files
            .iter()
            .find(|(p, _)| p == path)
            .expect("file in layout")
            .1
    }

    fn all_chunks(&self) -> Vec<Location> {
        self.files
            .iter()
            .flat_map(|(_, c)| c.iter().map(|(l, _)| *l))
            .collect()
    }
}

#[test]
fn listing_a_folder_fetches_no_file_content_and_no_sub_folders() {
    let f = fixture();
    let layout = layout(&f);
    let r = reader(&f, ReaderConfig::default());

    let entries = r.list(r.root()).expect("list root");

    let mut names: Vec<(&str, NodeKind, u64)> = entries
        .iter()
        .map(|e| (e.name.as_str(), e.attr.kind, e.attr.size))
        .collect();
    names.sort_by_key(|e| e.0);
    assert_eq!(
        names,
        vec![
            ("big.bin", NodeKind::File, f.big.len() as u64),
            ("empty.dat", NodeKind::File, 0),
            ("small.txt", NodeKind::File, f.small.len() as u64),
            ("sub", NodeKind::Dir, 0),
        ]
    );
    let reads = f.store.reads();
    for chunk in layout.all_chunks() {
        assert!(!reads.contains(&chunk), "listing fetched Chunk {chunk:?}");
    }
    let sub = layout.folders.iter().find(|(p, _)| p == "sub").unwrap().1;
    assert!(
        !reads.contains(&sub),
        "listing the root opened the sub-folder"
    );
}

#[test]
fn reading_a_file_again_is_served_from_the_read_cache() {
    let f = fixture();
    let r = reader(&f, ReaderConfig::default());
    let big = r.lookup(r.root(), "big.bin").expect("lookup");
    let (start, len) = (3 * 1024 * 1024 + 17, 2 * 1024 * 1024);

    let (first, eof) = r.read(big, start, len).expect("first read");
    assert_eq!(
        first,
        &f.big[start as usize..(start + u64::from(len)) as usize]
    );
    assert!(!eof);

    f.store.clear();
    let (again, _) = r.read(big, start, len).expect("second read");
    assert_eq!(again, first);
    assert_eq!(f.store.reads(), vec![], "a cached read reached 0G");
}

#[test]
fn reads_at_and_past_the_end_of_a_file_fetch_nothing_more() {
    let f = fixture();
    let r = reader(&f, ReaderConfig::default());
    let small = r.lookup(r.root(), "small.txt").expect("lookup");
    let empty = r.lookup(r.root(), "empty.dat").expect("lookup");

    // A read that runs off the end is cut short and flagged as end of file.
    let (tail, eof) = r.read(small, 3_990, 1024 * 1024).expect("tail read");
    assert_eq!(tail, &f.small[3_990..]);
    assert!(eof);

    // Quick Look reads up to 1 MiB past the end of small files (spike #1).
    f.store.clear();
    assert_eq!(
        r.read(small, 4_000, 128 * 1024).expect("past end"),
        (vec![], true)
    );
    assert_eq!(
        r.read(small, 900_000, 128 * 1024).expect("far past end"),
        (vec![], true)
    );
    assert_eq!(r.read(empty, 0, 4096).expect("empty file"), (vec![], true));
    assert_eq!(f.store.reads(), vec![]);
}

/// Waits up to 2 s for `cond`, since read-ahead runs in the background.
fn eventually(cond: impl Fn() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cond()
}

/// The index of the Chunk holding byte `pos` of a file with these Chunks.
fn chunk_index_at(chunks: &[(Location, u64)], pos: u64) -> usize {
    let mut start = 0;
    for (i, (_, len)) in chunks.iter().enumerate() {
        if pos < start + len {
            return i;
        }
        start += len;
    }
    panic!("byte {pos} is past the end of the file");
}

#[test]
fn sequential_reads_fetch_the_next_four_chunks_ahead() {
    let f = fixture();
    let layout = layout(&f);
    let chunks = layout.chunks_of("big.bin");
    let r = reader(&f, ReaderConfig::default());
    let big = r.lookup(r.root(), "big.bin").expect("lookup");
    const MIB: u32 = 1024 * 1024;

    r.read(big, 0, MIB).expect("first read");
    r.read(big, u64::from(MIB), MIB)
        .expect("second, sequential read");

    let last = chunk_index_at(chunks, 2 * u64::from(MIB) - 1);
    assert!(last + 5 < chunks.len(), "fixture too small for this test");
    let ahead: Vec<Location> = chunks[last + 1..=last + 4].iter().map(|c| c.0).collect();
    assert!(
        eventually(|| ahead.iter().all(|c| f.store.reads().contains(c))),
        "read-ahead did not fetch the next 4 Chunks"
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        !f.store.reads().contains(&chunks[last + 5].0),
        "read-ahead went further than 4 Chunks"
    );

    // The Chunks fetched ahead are then served from RAM.
    f.store.clear();
    let ahead_start: u64 = chunks[..=last].iter().map(|c| c.1).sum();
    r.read(big, ahead_start, MIB)
        .expect("read into the read-ahead");
    assert!(!f.store.reads().contains(&chunks[last + 1].0));
}

#[test]
fn a_random_read_does_not_read_ahead() {
    let f = fixture();
    let layout = layout(&f);
    let chunks = layout.chunks_of("big.bin");
    let r = reader(&f, ReaderConfig::default());
    let big = r.lookup(r.root(), "big.bin").expect("lookup");
    f.store.clear();

    let offset = 5 * 1024 * 1024;
    r.read(big, offset, 4096).expect("read");
    std::thread::sleep(Duration::from_millis(100));

    assert_eq!(
        f.store.reads(),
        vec![chunks[chunk_index_at(chunks, offset)].0]
    );
}

fn short_deadline() -> ReaderConfig {
    ReaderConfig {
        fetch_timeout: Duration::from_millis(300),
        ..ReaderConfig::default()
    }
}

#[test]
fn a_read_that_0g_does_not_answer_times_out_and_the_late_chunk_is_still_cached() {
    let f = fixture();
    let r = reader(&f, short_deadline());
    let big = r.lookup(r.root(), "big.bin").expect("lookup");
    f.store.clear();

    f.store.stall(true);
    let started = Instant::now();
    let result = r.read(big, 0, 4096);
    let waited = started.elapsed();
    assert!(matches!(result, Err(Error::Timeout)), "got {result:?}");
    assert!(
        waited >= Duration::from_millis(300) && waited < Duration::from_secs(1),
        "timed out after {waited:?}"
    );

    // The network comes back: the fetch that timed out finishes and fills the cache.
    f.store.stall(false);
    assert!(
        eventually(|| r.read(big, 0, 4096).is_ok()),
        "the retry never succeeded"
    );
    let (bytes, _) = r.read(big, 0, 4096).expect("retry");
    assert_eq!(bytes, &f.big[..4096]);
    assert_eq!(
        f.store.reads().len(),
        1,
        "the retry fetched the Chunk again"
    );
}

#[test]
fn listing_a_folder_that_0g_does_not_answer_times_out() {
    let f = fixture();
    let r = reader(&f, short_deadline());

    f.store.stall(true);
    let result = r.list(r.root());
    f.store.stall(false);

    assert!(matches!(result, Err(Error::Timeout)), "got {result:?}");
}

#[test]
fn a_full_read_cache_evicts_the_least_recently_used_chunk() {
    let f = fixture();
    let layout = layout(&f);
    let chunks = layout.chunks_of("big.bin");
    assert!(chunks.len() > 9, "fixture too small for this test");
    let start_of = |i: usize| chunks[..i].iter().map(|c| c.1).sum::<u64>();
    let picked = [0, 3, 6, 9];
    // Room for the last three picked Chunks, not all four.
    let capacity = picked[1..].iter().map(|&i| chunks[i].1).sum();
    let r = reader(
        &f,
        ReaderConfig {
            cache_bytes: capacity,
            ..ReaderConfig::default()
        },
    );
    let big = r.lookup(r.root(), "big.bin").expect("lookup");
    for i in picked {
        r.read(big, start_of(i), 100).expect("read");
    }

    f.store.clear();
    for i in [9, 6, 3] {
        r.read(big, start_of(i), 100).expect("cached read");
    }
    assert_eq!(f.store.reads(), vec![], "a recently used Chunk was evicted");

    r.read(big, start_of(0), 100).expect("evicted read");
    assert_eq!(f.store.reads(), vec![chunks[0].0]);
}

#[test]
fn a_retry_right_after_a_timeout_fails_fast_while_0g_is_still_silent() {
    // The macOS client retries a READ that failed with EIO straight away. Waiting out a
    // second deadline would double what the app waits (seen on a real mount, issue #6).
    let f = fixture();
    let r = reader(&f, short_deadline());
    let big = r.lookup(r.root(), "big.bin").expect("lookup");

    f.store.stall(true);
    assert!(matches!(r.read(big, 0, 4096), Err(Error::Timeout)));
    let retried = Instant::now();
    let retry = r.read(big, 0, 4096);
    let retry_took = retried.elapsed();

    // Once a deadline has passed since giving up, a read waits for 0G again.
    std::thread::sleep(Duration::from_millis(350));
    let later = Instant::now();
    let late = r.read(big, 0, 4096);
    let late_took = later.elapsed();
    f.store.stall(false);

    assert!(matches!(retry, Err(Error::Timeout)), "got {retry:?}");
    // The retry waits an eighth of the deadline, 37.5 ms. Allowing up to half the deadline
    // leaves room for a busy CI runner and still tells it from a second full deadline.
    assert!(
        retry_took < Duration::from_millis(150),
        "the retry waited {retry_took:?}"
    );
    assert!(matches!(late, Err(Error::Timeout)), "got {late:?}");
    assert!(
        late_took >= Duration::from_millis(300),
        "the later read waited only {late_took:?}"
    );
}

#[test]
fn listing_a_folder_of_many_files_keeps_the_number_of_fetches_in_flight_bounded() {
    // A photo folder can hold thousands of files, and a listing fetches each one's
    // Chunk-list node. Starting them all at once would start thousands of threads.
    let mut root = SourceDir::new();
    for i in 0..300 {
        root.insert_file(format!("img-{i:04}.jpg"), bytes(i, 64));
    }
    let store = Arc::new(Recording::default());
    let drive = Drive::generate();
    let head = seed(store.as_ref(), &drive, &root, None).expect("seed");
    let r = DriveView::new(
        Arc::clone(&store),
        &drive,
        Some(head),
        ReaderConfig::default(),
    );

    let listed = r.list(r.root()).expect("list");

    assert_eq!(listed.len(), 300);
    assert!(listed.iter().all(|e| e.attr.size == 64));
    let most = store.most_concurrent_reads();
    assert!(most <= FETCH_WORKERS, "{most} reads were in flight at once");
}

#[test]
fn a_read_someone_waits_for_goes_ahead_of_queued_read_ahead() {
    // Read-ahead can queue more fetches than there are workers. A read that a caller is
    // waiting for must not queue behind them, or it misses its deadline (seen on Galileo).
    let f = fixture();
    let layout = layout(&f);
    let chunks = layout.chunks_of("big.bin");
    assert!(chunks.len() > 6, "the far read must miss the read-ahead");
    let r = reader(
        &f,
        ReaderConfig {
            fetch_timeout: Duration::from_millis(1000),
            fetch_workers: 1,
            ..ReaderConfig::default()
        },
    );
    let big = r.lookup(r.root(), "big.bin").expect("lookup");
    // Both reads stay inside the first Chunk, so only the first fetches anything.
    let first_len = u32::try_from(chunks[0].1).unwrap();
    r.read(big, 0, first_len - 1).expect("first read");

    // From here each fetch takes 300 ms, so all four read-ahead fetches the sequential
    // read starts are slow. Queued behind them, the far read would wait at least
    // 5 x 300 ms, past its 1 s deadline. Ahead of them it waits for the fetch the worker
    // is on and its own, about 600 ms.
    *f.store.latency.lock().unwrap() = Duration::from_millis(300);
    r.read(big, u64::from(first_len - 1), 1)
        .expect("sequential read");
    let far = chunks[..chunks.len() - 1].iter().map(|c| c.1).sum::<u64>();
    let started = Instant::now();
    let result = r.read(big, far, 4096);
    let took = started.elapsed();
    *f.store.latency.lock().unwrap() = Duration::ZERO;

    assert!(result.is_ok(), "got {result:?} after {took:?}");
}
