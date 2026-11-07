//! Tests for saving through a mounted Drive (issue #9, SPEC §5.5). They change a Drive
//! through its view, let the Committer carry the changes to the in-RAM fake 0G, then
//! open the Drive again from its new Head, as a remount would.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use slashfs_core::pack::Pack;
use slashfs_core::storage::{Storage, TxSeq, fake::FakeStorage};
use slashfs_core::view::{DriveView, ROOT, ReaderConfig};
use slashfs_core::{CommitConfig, Committer, Drive, Error, Head, HeadStore, Result};

const MIB: usize = 1024 * 1024;

/// A deterministic pseudo-random byte stream, so FastCDC finds several cut points.
fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect()
}

/// The fake 0G, with a gate that can hold Commits back and let them through one by one.
#[derive(Default)]
struct Store {
    inner: FakeStorage,
    /// How many more Commits may go through; `None` for any number.
    permits: Mutex<Option<usize>>,
    opened: Condvar,
}

impl Store {
    /// Lets `permits` more Commits through, or any number for `None`.
    fn permit(&self, permits: Option<usize>) {
        *self.permits.lock().unwrap() = permits;
        self.opened.notify_all();
    }
}

impl Storage for Store {
    fn commit(&self, drive_id: &[u8; 32], packs: &[Pack]) -> Result<Vec<TxSeq>> {
        let mut permits = self.permits.lock().unwrap();
        while *permits == Some(0) {
            permits = self.opened.wait(permits).unwrap();
        }
        if let Some(left) = permits.as_mut() {
            *left -= 1;
        }
        drop(permits);
        self.inner.commit(drive_id, packs)
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> Result<Vec<u8>> {
        self.inner.read_range(tx_seq, offset, length)
    }
}

/// The Drive's Head as its Durable Object keeps it: moved only by compare-and-swap.
#[derive(Default)]
struct Heads {
    head: Mutex<Option<Head>>,
}

impl Heads {
    fn get(&self) -> Option<Head> {
        *self.head.lock().unwrap()
    }
}

impl HeadStore for Heads {
    fn move_head(&self, _drive_id: &[u8; 32], expected: Option<Head>, head: Head) -> Result<()> {
        let mut current = self.head.lock().unwrap();
        if *current != expected {
            return Err(Error::HeadMoved { current: *current });
        }
        *current = Some(head);
        Ok(())
    }
}

/// A mounted Drive: its view, its Committer, and what they talk to.
struct Mounted {
    store: Arc<Store>,
    heads: Arc<Heads>,
    drive: Drive,
    view: Arc<DriveView<Store>>,
    committer: Committer<Store>,
}

/// Commits after 50 ms of quiet, so the tests do not wait SPEC's 2 s.
fn quick() -> CommitConfig {
    CommitConfig {
        idle: Duration::from_millis(50),
        retry: Duration::from_millis(50),
        ..CommitConfig::default()
    }
}

fn mount_new(config: CommitConfig) -> Mounted {
    let store = Arc::new(Store::default());
    mount(store, Arc::new(Heads::default()), Drive::generate(), config)
}

fn mount(store: Arc<Store>, heads: Arc<Heads>, drive: Drive, config: CommitConfig) -> Mounted {
    let view = Arc::new(DriveView::new(
        Arc::clone(&store),
        &drive,
        heads.get(),
        ReaderConfig::default(),
    ));
    let committer = Committer::start(
        Arc::clone(&view),
        Arc::clone(&heads) as Arc<dyn HeadStore>,
        config,
    )
    .unwrap();
    Mounted {
        store,
        heads,
        drive,
        view,
        committer,
    }
}

impl Mounted {
    /// Unmounts and mounts the Drive again from its Head, with nothing kept in RAM.
    fn remount(self) -> Self {
        self.store.permit(None);
        assert!(
            self.view.wait_until_committed(Duration::from_secs(10)),
            "{:?}",
            self.view.status()
        );
        self.committer.stop();
        mount(self.store, self.heads, self.drive, quick())
    }

    fn path(&self, path: &str) -> u64 {
        path.split('/')
            .fold(ROOT, |dir, name| self.view.lookup(dir, name).unwrap())
    }

    fn save(&self, dir: u64, name: &str, content: &[u8]) -> u64 {
        let id = self.view.create_file(dir, name, false).unwrap().id;
        self.view.set_attr(id, Some(0), None).unwrap();
        for (i, piece) in content.chunks(256 * 1024).enumerate() {
            self.view.write(id, (i * 256 * 1024) as u64, piece).unwrap();
        }
        id
    }

    fn contents(&self, path: &str) -> Vec<u8> {
        let id = self.path(path);
        let size = self.view.getattr(id).unwrap().size;
        let mut out = Vec::new();
        while (out.len() as u64) < size {
            let (piece, _) = self.view.read(id, out.len() as u64, 1 << 20).unwrap();
            assert!(!piece.is_empty());
            out.extend_from_slice(&piece);
        }
        out
    }

    fn names(&self, dir: u64) -> Vec<String> {
        let mut names: Vec<String> = self
            .view
            .list(dir)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        names.sort();
        names
    }
}

fn eventually(within: Duration, cond: impl Fn() -> bool) -> bool {
    let give_up = Instant::now() + within;
    while Instant::now() < give_up {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cond()
}

#[test]
fn a_save_returns_before_any_commit_and_reads_back_from_ram() {
    let m = mount_new(CommitConfig {
        idle: Duration::from_secs(3600),
        ..quick()
    });
    let text = b"Dear diary, today I saved a file.\n";

    let id = m.save(ROOT, "diary.txt", text);

    assert!(m.store.inner.commits().is_empty(), "nothing went to 0G yet");
    assert_eq!(m.view.read(id, 0, 4096).unwrap(), (text.to_vec(), true));
    let status = m.view.status();
    assert!(status.pending);
    assert_eq!(status.pending_bytes, text.len() as u64);
}

#[test]
fn pending_changes_commit_after_idle_and_survive_a_remount() {
    let m = mount_new(quick());
    let docs = m.view.mkdir(ROOT, "docs").unwrap().id;
    let notes = m.view.mkdir(docs, "notes").unwrap().id;
    let big = bytes(1, 6 * MIB + 77);
    m.save(ROOT, "hello.txt", b"hello");
    m.save(notes, "big.bin", &big);
    m.save(docs, "empty", b"");

    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
    let status = m.view.status();
    assert_eq!(status.pending_bytes, 0);
    let last = status.last_commit.expect("a Commit landed");
    assert_eq!(m.heads.get(), Some(last.head));

    let m = m.remount();
    assert_eq!(m.names(ROOT), ["docs", "hello.txt"]);
    assert_eq!(m.names(m.path("docs")), ["empty", "notes"]);
    assert_eq!(m.contents("hello.txt"), b"hello");
    assert_eq!(m.contents("docs/notes/big.bin"), big);
    assert_eq!(m.contents("docs/empty"), b"");
}

#[test]
fn with_the_spec_defaults_a_commit_waits_for_two_idle_seconds() {
    let m = mount_new(CommitConfig::default());
    m.save(ROOT, "a.txt", b"a");

    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        m.store.inner.commits().is_empty(),
        "committed before 2 s idle"
    );

    assert!(eventually(Duration::from_secs(3), || {
        !m.store.inner.commits().is_empty()
    }));
}

#[test]
fn calls_that_leave_nothing_more_pending_do_not_hold_a_commit_off() {
    let m = mount_new(CommitConfig {
        idle: Duration::from_millis(300),
        ..quick()
    });
    let id = m.save(ROOT, "a.txt", b"a");

    // Setting a time and failing to make a taken name change nothing to Commit.
    let busy_until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < busy_until {
        m.view
            .set_attr(id, None, Some(std::time::SystemTime::now()))
            .unwrap();
        assert!(m.view.create_file(ROOT, "a.txt", true).is_err());
        std::thread::sleep(Duration::from_millis(50));
    }

    assert_eq!(m.store.inner.commits().len(), 1);
}

#[test]
fn a_commit_starts_once_enough_is_pending_without_waiting_for_idle() {
    let m = mount_new(CommitConfig {
        idle: Duration::from_secs(3600),
        max_pending: MIB as u64,
        ..quick()
    });

    m.save(ROOT, "video.mov", &bytes(2, 2 * MIB));

    assert!(eventually(Duration::from_secs(10), || {
        m.view.status().last_commit.is_some()
    }));
}

#[test]
fn editing_part_of_a_large_file_commits_only_the_changed_chunks_and_the_nodes_on_its_path() {
    // Commit only when told to, so the whole file lands in the first Commit however
    // slowly the test machine writes it.
    let m = mount_new(CommitConfig {
        idle: Duration::from_secs(3600),
        ..quick()
    });
    let a = m.view.mkdir(ROOT, "a").unwrap().id;
    let b = m.view.mkdir(a, "b").unwrap().id;
    m.view.mkdir(ROOT, "untouched").unwrap();
    let mut big = bytes(3, 24 * MIB);
    let id = m.save(b, "big.bin", &big);
    m.committer.drain();
    assert!(m.view.wait_until_committed(Duration::from_secs(20)));
    let first = m.view.status().last_commit.unwrap();
    assert!(first.new_chunks > 8, "{first:?}");

    let edit = b"an edit in the middle";
    let at = 12 * MIB + 5;
    m.view.write(id, at as u64, edit).unwrap();
    big[at..at + edit.len()].copy_from_slice(edit);
    assert!(m.view.wait_until_committed(Duration::from_secs(20)));

    let second = m.view.status().last_commit.unwrap();
    assert!(second.new_chunks <= 2, "{second:?}");
    assert!(second.kept_chunks >= first.new_chunks - 1, "{second:?}");
    // The file's node, then `b`, `a` and the root above it: nothing for `untouched`.
    assert_eq!(second.nodes, 4, "{second:?}");
    assert!(
        second.pack_bytes <= 2 * 4 * MIB as u64 + MIB as u64,
        "{second:?}"
    );
    let m = m.remount();
    assert_eq!(m.contents("a/b/big.bin"), big);
}

#[test]
fn each_commit_is_one_transaction_even_when_it_needs_several_packs() {
    let m = mount_new(CommitConfig {
        pack_cap: MIB as u64,
        idle: Duration::from_secs(3600),
        ..quick()
    });

    m.save(ROOT, "a.bin", &bytes(4, 3 * MIB));
    m.save(ROOT, "b.bin", &bytes(5, 3 * MIB));
    m.committer.drain();

    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
    let commits = m.store.inner.commits();
    assert_eq!(commits.len(), 1, "{commits:?}");
    assert!(commits[0] > 1, "{commits:?}");
    assert_eq!(m.view.status().last_commit.unwrap().packs, commits[0]);
}

#[test]
fn changes_made_while_a_commit_runs_stay_pending_for_the_next_one() {
    let m = mount_new(quick());
    let mut expected = bytes(6, 3 * MIB);
    m.store.permit(Some(0));
    let id = m.save(ROOT, "doc.bin", &expected);
    assert!(eventually(Duration::from_secs(5), || m
        .view
        .status()
        .committing));

    // While the first Commit is held: overwrite part of what it carries, cut the file
    // short, then grow it again past the cut.
    m.view.write(id, 10, b"newer").unwrap();
    expected[10..15].copy_from_slice(b"newer");
    m.view.set_attr(id, Some(2 * MIB as u64), None).unwrap();
    expected.truncate(2 * MIB);
    m.view.write(id, (2 * MIB + 100) as u64, b"tail").unwrap();
    expected.resize(2 * MIB + 100, 0);
    expected.extend_from_slice(b"tail");
    m.save(ROOT, "later.txt", b"later");

    // Let the first Commit land, and hold the next one back.
    m.store.permit(Some(1));
    assert!(eventually(Duration::from_secs(5), || {
        m.view.status().last_commit.is_some()
    }));
    assert_eq!(m.store.inner.commits().len(), 1);
    assert!(
        m.view.status().pending,
        "the later changes are still Pending"
    );
    assert_eq!(m.contents("doc.bin"), expected);

    let m = m.remount();
    assert_eq!(m.store.inner.commits().len(), 2);
    assert_eq!(m.contents("doc.bin"), expected);
    assert_eq!(m.contents("later.txt"), b"later");
}

#[test]
fn status_counts_pending_bytes_once_however_often_they_are_overwritten() {
    let m = mount_new(CommitConfig {
        idle: Duration::from_secs(3600),
        ..quick()
    });
    let id = m.save(ROOT, "a.bin", &bytes(7, 1000));

    m.view.write(id, 500, &bytes(8, 1000)).unwrap();
    m.view.write(id, 0, &bytes(9, 200)).unwrap();
    assert_eq!(m.view.status().pending_bytes, 1500);

    m.view.set_attr(id, Some(100), None).unwrap();
    assert_eq!(m.view.status().pending_bytes, 100);
    m.view.remove(ROOT, "a.bin").unwrap();
    assert_eq!(m.view.status().pending_bytes, 0);
}

#[test]
fn draining_commits_at_once_instead_of_waiting_for_idle() {
    let m = mount_new(CommitConfig {
        idle: Duration::from_secs(3600),
        ..quick()
    });
    m.save(ROOT, "a.txt", b"a");
    assert!(!m.view.wait_until_committed(Duration::from_millis(200)));

    m.committer.drain();

    assert!(m.view.wait_until_committed(Duration::from_secs(5)));
}

#[test]
fn a_head_moved_by_another_writer_stops_commits_and_keeps_the_changes_pending() {
    let m = mount_new(quick());
    *m.heads.head.lock().unwrap() = Some(Head {
        root: slashfs_core::manifest::Location {
            tx_seq: TxSeq(999),
            offset: 0,
            length: 100,
        },
    });

    m.save(ROOT, "a.txt", b"a");

    assert!(eventually(Duration::from_secs(5), || m
        .view
        .status()
        .blocked));
    assert!(!m.view.wait_until_committed(Duration::from_millis(300)));
    let status = m.view.status();
    assert!(status.pending);
    assert_eq!(status.pending_bytes, 1);
    assert!(status.last_error.unwrap().contains("Head moved"));
}

#[test]
fn a_safe_save_through_a_temporary_file_and_a_rename_survives_a_remount() {
    let m = mount_new(quick());
    m.save(ROOT, "letter.txt", b"first draft");
    let m = m.remount();

    // What TextEdit does: write the new version into a temporary folder, move it over
    // the original, and remove the folder.
    let tmp = m.view.mkdir(ROOT, "(A Document Being Saved)").unwrap().id;
    m.save(tmp, "letter.txt", b"final version");
    m.view
        .rename(tmp, "letter.txt", ROOT, "letter.txt")
        .unwrap();
    m.view.remove(ROOT, "(A Document Being Saved)").unwrap();

    let m = m.remount();
    assert_eq!(m.names(ROOT), ["letter.txt"]);
    assert_eq!(m.contents("letter.txt"), b"final version");
}

#[test]
fn a_file_cut_short_and_grown_reads_zeros_in_between_after_a_remount() {
    let m = mount_new(quick());
    let id = m.save(ROOT, "a.bin", &bytes(10, 600_000));
    let m = m.remount();
    let id2 = m.path("a.bin");
    assert_ne!(id, 0);

    m.view.set_attr(id2, Some(1000), None).unwrap();
    m.view.write(id2, 5000, b"end").unwrap();

    let mut expected = bytes(10, 600_000)[..1000].to_vec();
    expected.resize(5000, 0);
    expected.extend_from_slice(b"end");
    assert_eq!(m.contents("a.bin"), expected);
    let m = m.remount();
    assert_eq!(m.contents("a.bin"), expected);
}

#[test]
fn names_that_are_taken_or_invalid_are_refused() {
    let m = mount_new(quick());
    let dir = m.view.mkdir(ROOT, "dir").unwrap().id;
    m.save(dir, "f", b"x");

    assert!(matches!(
        m.view.create_file(ROOT, "dir", false),
        Err(Error::Exists(_))
    ));
    assert!(matches!(
        m.view.create_file(dir, "f", true),
        Err(Error::Exists(_))
    ));
    assert!(matches!(m.view.mkdir(ROOT, "dir"), Err(Error::Exists(_))));
    assert!(matches!(
        m.view.mkdir(ROOT, ".."),
        Err(Error::InvalidName(_))
    ));
    assert!(matches!(
        m.view.mkdir(ROOT, &"x".repeat(256)),
        Err(Error::NameTooLong)
    ));
    assert!(matches!(
        m.view.remove(ROOT, "dir"),
        Err(Error::NotEmpty(_))
    ));
    assert!(matches!(
        m.view.rename(ROOT, "dir", dir, "inside"),
        Err(Error::InvalidMove)
    ));
    // A plain create of an existing file returns it as it is.
    assert_eq!(m.view.create_file(dir, "f", false).unwrap().size, 1);
}
