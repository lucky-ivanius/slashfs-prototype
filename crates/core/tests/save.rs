//! Tests for saving and managing files through a mounted Drive (issues #9 and #10, SPEC
//! §5.5). They change a Drive through its view, let the Committer carry the changes to
//! the in-RAM fake 0G, then open the Drive again from its new Head, as a remount would.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use slashfs_core::pack::Pack;
use slashfs_core::storage::{SEGMENT_SIZE, Storage, TxSeq, fake::FakeStorage};
use slashfs_core::view::{DriveView, MemoryPressure, ROOT, ReaderConfig, pending_cap};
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
    /// While set, every Commit fails as if the network were down.
    offline: AtomicBool,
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
        if self.offline.load(Ordering::SeqCst) {
            return Err(Error::Storage("network unreachable".to_string()));
        }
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
    fn move_head(
        &self,
        _drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        _generation: u32,
    ) -> Result<()> {
        let mut current = self.head.lock().unwrap();
        if *current != expected {
            return Err(Error::HeadMoved { current: *current });
        }
        *current = Some(head);
        Ok(())
    }

    fn newest_keys(&self, _drive_id: &[u8; 32]) -> Result<slashfs_core::crypto::DriveKeys> {
        Err(Error::Internal(
            "this Drive never gets a new Drive Key Generation",
        ))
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
    mount_with(store, heads, drive, config, ReaderConfig::default())
}

fn mount_with(
    store: Arc<Store>,
    heads: Arc<Heads>,
    drive: Drive,
    config: CommitConfig,
    reader: ReaderConfig,
) -> Mounted {
    let view = Arc::new(DriveView::new(
        Arc::clone(&store),
        &drive,
        heads.get(),
        reader,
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

    /// [`remount`](Self::remount) with `reader` limits.
    fn remount_with(self, reader: ReaderConfig) -> Self {
        self.store.permit(None);
        assert!(self.view.wait_until_committed(Duration::from_secs(10)));
        self.committer.stop();
        mount_with(self.store, self.heads, self.drive, quick(), reader)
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

#[test]
fn moving_a_folder_of_many_files_is_one_commit_that_uploads_no_file_content() {
    let m = mount_new(quick());
    let photos = m.view.mkdir(ROOT, "photos").unwrap().id;
    let year = m.view.mkdir(photos, "2026").unwrap().id;
    m.view.mkdir(ROOT, "archive").unwrap();
    for i in 0..300 {
        m.save(year, &format!("img-{i:03}.jpg"), &bytes(i, 3000));
    }
    let m = m.remount();
    let commits = m.store.inner.commits().len();

    let archive = m.path("archive");
    m.view
        .rename(ROOT, "photos", archive, "old photos")
        .unwrap();

    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
    assert_eq!(m.store.inner.commits().len(), commits + 1);
    let last = m.view.status().last_commit.unwrap();
    assert_eq!(last.new_chunks, 0, "{last:?}");
    // The root and `archive`: the moved folder and everything in it stay where they are.
    assert_eq!(last.nodes, 2, "{last:?}");
    // One Pack of the smallest size: one 0G segment.
    assert_eq!(last.packs, 1, "{last:?}");
    assert_eq!(last.pack_bytes, SEGMENT_SIZE, "{last:?}");
    let m = m.remount();
    assert_eq!(m.names(ROOT), ["archive"]);
    assert_eq!(m.names(m.path("archive/old photos/2026")).len(), 300);
    assert_eq!(
        m.contents("archive/old photos/2026/img-123.jpg"),
        bytes(123, 3000)
    );
}

#[test]
fn delete_truncate_and_remove_folder_survive_a_remount() {
    let m = mount_new(quick());
    let big = bytes(11, 3 * MIB);
    m.save(ROOT, "gone.txt", b"delete me");
    m.save(ROOT, "cut.bin", &big);
    m.save(ROOT, "emptied.txt", b"soon empty");
    let tree = m.view.mkdir(ROOT, "tree").unwrap().id;
    let branch = m.view.mkdir(tree, "branch").unwrap().id;
    m.save(branch, "leaf.txt", b"leaf");
    m.view.mkdir(ROOT, "empty").unwrap();
    let m = m.remount();

    m.view.remove(ROOT, "gone.txt").unwrap();
    m.view
        .set_attr(m.path("cut.bin"), Some(1000), None)
        .unwrap();
    m.view
        .set_attr(m.path("emptied.txt"), Some(0), None)
        .unwrap();
    // What `rm -r` does: empty each folder, deepest first, then remove it.
    let (tree, branch) = (m.path("tree"), m.path("tree/branch"));
    m.view.remove(branch, "leaf.txt").unwrap();
    m.view.remove(tree, "branch").unwrap();
    m.view.remove(ROOT, "tree").unwrap();
    m.view.remove(ROOT, "empty").unwrap();

    let m = m.remount();
    assert_eq!(m.names(ROOT), ["cut.bin", "emptied.txt"]);
    assert_eq!(m.contents("cut.bin"), big[..1000]);
    assert_eq!(m.contents("emptied.txt"), b"");
}

#[test]
fn macos_metadata_files_are_stored_like_any_other_file() {
    let m = mount_new(quick());
    let ds_store = bytes(12, 6148);
    let apple_double = bytes(13, 4096);
    m.save(ROOT, "letter.txt", b"Dear Finder,");
    // What Finder does when it copies a file in: it makes the AppleDouble file, writes
    // it, removes it and makes it again within the one copy.
    m.save(ROOT, "._letter.txt", &bytes(14, 4096));
    m.view.remove(ROOT, "._letter.txt").unwrap();
    m.save(ROOT, "._letter.txt", &apple_double);
    m.view.create_file(ROOT, ".DS_Store", true).unwrap();
    m.save(ROOT, ".DS_Store", &ds_store);
    m.save(ROOT, "._.DS_Store", b"\0\x05\x16\x07");

    let m = m.remount();
    assert_eq!(
        m.names(ROOT),
        [".DS_Store", "._.DS_Store", "._letter.txt", "letter.txt"]
    );
    assert_eq!(m.contents("._letter.txt"), apple_double);
    assert_eq!(m.contents(".DS_Store"), ds_store);
    assert_eq!(m.contents("._.DS_Store"), b"\0\x05\x16\x07");
}

#[test]
fn a_save_that_renames_a_temporary_file_over_the_original_in_its_folder_survives_a_remount() {
    let m = mount_new(quick());
    let docs = m.view.mkdir(ROOT, "docs").unwrap().id;
    m.save(docs, "notes.md", &bytes(15, 2 * MIB));
    let m = m.remount();

    // What `git`, `vim` and most editors do: write the new version beside the original,
    // then rename it over the original in one step.
    let docs = m.path("docs");
    for round in 0..3_u64 {
        m.save(docs, "notes.md.tmp", &bytes(100 + round, 2 * MIB));
        m.view
            .rename(docs, "notes.md.tmp", docs, "notes.md")
            .unwrap();
    }

    assert_eq!(m.names(docs), ["notes.md"]);
    let m = m.remount();
    assert_eq!(m.names(m.path("docs")), ["notes.md"]);
    assert_eq!(m.contents("docs/notes.md"), bytes(102, 2 * MIB));
}

#[test]
fn moves_and_removals_made_while_a_commit_runs_land_in_the_next_one() {
    let m = mount_new(quick());
    let a = m.view.mkdir(ROOT, "a").unwrap().id;
    let b = m.view.mkdir(ROOT, "b").unwrap().id;
    m.save(a, "moved.txt", b"moved");
    m.save(a, "removed.txt", b"removed");
    m.save(b, "replaced.txt", b"old");
    m.save(ROOT, "new.txt", b"new");
    m.store.permit(Some(0));
    m.committer.drain();
    assert!(eventually(Duration::from_secs(5), || m
        .view
        .status()
        .committing));

    // The held Commit carries every file above. Move and remove some of them under it.
    m.view.rename(a, "moved.txt", b, "moved.txt").unwrap();
    m.view.remove(a, "removed.txt").unwrap();
    m.view.rename(ROOT, "new.txt", b, "replaced.txt").unwrap();
    m.view.rename(ROOT, "a", b, "a").unwrap();

    let m = m.remount();
    assert_eq!(m.store.inner.commits().len(), 2);
    assert_eq!(m.names(ROOT), ["b"]);
    assert_eq!(m.names(m.path("b")), ["a", "moved.txt", "replaced.txt"]);
    assert!(m.names(m.path("b/a")).is_empty());
    assert_eq!(m.contents("b/moved.txt"), b"moved");
    assert_eq!(m.contents("b/replaced.txt"), b"new");
}

#[test]
fn a_git_style_burst_of_lock_files_and_object_folders_survives_a_remount() {
    // `git` takes a lock by making `<file>.lock` exclusively, writes it, then renames it
    // over `<file>`. Loose objects go into two-letter folders as temporary files that are
    // renamed into place.
    let m = mount_new(quick());
    let git = m.view.mkdir(ROOT, ".git").unwrap().id;
    let objects = m.view.mkdir(git, "objects").unwrap().id;
    let mut expected = Vec::new();
    for i in 0..40_u64 {
        let lock = m.view.create_file(git, "index.lock", true).unwrap().id;
        m.view.write(lock, 0, &bytes(200 + i, 5000)).unwrap();
        m.view.rename(git, "index.lock", git, "index").unwrap();

        let fan = format!("{:02x}", i * 7 % 256);
        let folder = match m.view.mkdir(objects, &fan) {
            Ok(made) => made.id,
            Err(Error::Exists(_)) => m.view.lookup(objects, &fan).unwrap(),
            Err(e) => panic!("{e}"),
        };
        let tmp = format!("tmp_obj_{i}");
        m.save(folder, &tmp, &bytes(300 + i, 700));
        let name = format!("{i:038x}");
        m.view.rename(folder, &tmp, folder, &name).unwrap();
        expected.push((format!(".git/objects/{fan}/{name}"), bytes(300 + i, 700)));
    }

    let m = m.remount();
    assert_eq!(m.names(m.path(".git")), ["index", "objects"]);
    assert_eq!(m.contents(".git/index"), bytes(239, 5000));
    for (path, content) in expected {
        assert_eq!(m.contents(&path), content, "{path}");
    }
}

// --- Buffer cap, backpressure and memory pressure (issue #11, SPEC §5.5.2) --------

const KIB: usize = 1024;

/// Reader limits with a Pending cap of `cap` bytes, small enough to reach in a test. Its
/// floor, for memory pressure, is a quarter of it.
fn capped(cap: u64) -> ReaderConfig {
    ReaderConfig {
        pending_cap: cap,
        pending_floor: cap / 4,
        ..ReaderConfig::default()
    }
}

fn mount_capped(cap: u64) -> Mounted {
    mount_with(
        Arc::new(Store::default()),
        Arc::new(Heads::default()),
        Drive::generate(),
        quick(),
        capped(cap),
    )
}

#[test]
fn a_write_that_would_pass_the_pending_cap_waits_until_a_commit_frees_room() {
    let m = mount_capped(MIB as u64);
    m.store.permit(Some(0));
    let id = m.view.create_file(ROOT, "big.bin", false).unwrap().id;
    let piece = bytes(7, 256 * KIB);
    for i in 0..4 {
        m.view.write(id, (i * 256 * KIB) as u64, &piece).unwrap();
    }
    assert_eq!(
        m.view.status().pending_bytes,
        MIB as u64,
        "the buffer is full"
    );

    let writer = {
        let view = Arc::clone(&m.view);
        let piece = piece.clone();
        std::thread::spawn(move || view.write(id, (4 * 256 * KIB) as u64, &piece))
    };
    std::thread::sleep(Duration::from_millis(300));
    assert!(!writer.is_finished(), "the write should wait for room");
    assert_eq!(m.view.status().pending_bytes, MIB as u64, "and add nothing");

    m.store.permit(None);
    writer
        .join()
        .unwrap()
        .expect("the write goes through once there is room");
    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
    assert_eq!(m.view.getattr(id).unwrap().size, (5 * 256 * KIB) as u64);
}

#[test]
fn a_write_waiting_on_a_full_buffer_makes_a_commit_due_without_waiting_for_idle() {
    // Idle is an hour and the buffer is far below the 64 MiB trigger, so only the waiting
    // write can start the Commit that frees room.
    let m = mount_with(
        Arc::new(Store::default()),
        Arc::new(Heads::default()),
        Drive::generate(),
        CommitConfig {
            idle: Duration::from_secs(3600),
            ..quick()
        },
        capped(MIB as u64),
    );
    let id = m.view.create_file(ROOT, "big.bin", false).unwrap().id;
    let piece = bytes(4, 256 * KIB);
    for i in 0..4 {
        m.view.write(id, (i * 256 * KIB) as u64, &piece).unwrap();
    }
    assert!(m.store.inner.commits().is_empty(), "nothing committed yet");

    let writer = {
        let view = Arc::clone(&m.view);
        std::thread::spawn(move || view.write(id, (4 * 256 * KIB) as u64, &piece))
    };

    assert!(
        eventually(Duration::from_secs(10), || writer.is_finished()),
        "the waiting write should have started a Commit"
    );
    writer.join().unwrap().unwrap();
    assert_eq!(m.store.inner.commits().len(), 1);
}

#[test]
fn quitting_while_a_write_waits_for_room_fails_the_write_instead_of_hanging() {
    let m = mount_capped(MIB as u64);
    m.store.offline.store(true, Ordering::SeqCst);
    let id = m.view.create_file(ROOT, "big.bin", false).unwrap().id;
    let piece = bytes(6, 256 * KIB);
    for i in 0..4 {
        m.view.write(id, (i * 256 * KIB) as u64, &piece).unwrap();
    }
    let writer = {
        let view = Arc::clone(&m.view);
        let piece = piece.clone();
        std::thread::spawn(move || view.write(id, (4 * 256 * KIB) as u64, &piece))
    };
    std::thread::sleep(Duration::from_millis(300));
    assert!(!writer.is_finished());

    drop(m.committer);

    let err = writer
        .join()
        .unwrap()
        .expect_err("no Commit can make room any more");
    assert!(matches!(err, Error::WritesStopped), "{err:?}");
}

#[test]
fn several_writes_waiting_on_a_full_buffer_are_all_released_without_passing_the_cap() {
    // Finder keeps many WRITEs in flight, so a full buffer holds more than one.
    let cap = MIB as u64;
    let m = mount_capped(cap);
    m.store.permit(Some(0));
    let id = m.view.create_file(ROOT, "big.bin", false).unwrap().id;
    let piece = bytes(3, 256 * KIB);
    for i in 0..4 {
        m.view.write(id, (i * 256 * KIB) as u64, &piece).unwrap();
    }
    let writers: Vec<_> = (4..8)
        .map(|i| {
            let view = Arc::clone(&m.view);
            let piece = piece.clone();
            std::thread::spawn(move || view.write(id, (i * 256 * KIB) as u64, &piece))
        })
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    assert!(writers.iter().all(|w| !w.is_finished()), "all four wait");

    m.store.permit(None);
    for writer in writers {
        writer.join().unwrap().expect("released");
        assert!(m.view.status().pending_bytes <= cap);
    }
    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
    let m = m.remount();
    assert_eq!(
        m.view.getattr(m.path("big.bin")).unwrap().size,
        (8 * 256 * KIB) as u64
    );
}

#[test]
fn a_long_copy_never_holds_more_than_the_cap_and_arrives_whole() {
    let cap = MIB as u64;
    let m = mount_capped(cap);
    let content = bytes(11, 12 * MIB + 5);
    let id = m.view.create_file(ROOT, "movie.bin", false).unwrap().id;

    let mut most = 0;
    for (i, piece) in content.chunks(256 * KIB).enumerate() {
        m.view.write(id, (i * 256 * KIB) as u64, piece).unwrap();
        most = most.max(m.view.status().pending_bytes);
    }

    assert!(most <= cap, "{most} bytes were Pending, over the {cap} cap");
    assert!(most > cap / 2, "the copy should have filled the buffer");
    let m = m.remount();
    assert_eq!(m.contents("movie.bin"), content);
}

#[test]
fn a_full_buffer_while_offline_pauses_the_write_and_it_resumes_when_the_network_returns() {
    let m = mount_capped(MIB as u64);
    m.store.offline.store(true, Ordering::SeqCst);
    let id = m.view.create_file(ROOT, "big.bin", false).unwrap().id;
    let piece = bytes(5, 256 * KIB);
    for i in 0..4 {
        m.view.write(id, (i * 256 * KIB) as u64, &piece).unwrap();
    }
    let writer = {
        let view = Arc::clone(&m.view);
        let piece = piece.clone();
        std::thread::spawn(move || view.write(id, (4 * 256 * KIB) as u64, &piece))
    };

    assert!(eventually(Duration::from_secs(5), || {
        m.view.status().last_error.is_some()
    }));
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !writer.is_finished(),
        "offline, the write waits and does not fail"
    );
    assert_eq!(m.view.status().pending_bytes, MIB as u64);

    m.store.offline.store(false, Ordering::SeqCst);
    writer.join().unwrap().expect("the write resumes");
    let m = m.remount();
    assert_eq!(
        m.view.getattr(m.path("big.bin")).unwrap().size,
        (5 * 256 * KIB) as u64
    );
}

#[test]
fn a_write_waiting_on_a_full_buffer_goes_through_once_its_commit_merges_with_another_writers() {
    let m = mount_capped(MIB as u64);
    let other = mount(
        Arc::clone(&m.store),
        Arc::clone(&m.heads),
        m.drive.clone(),
        quick(),
    );
    other.save(ROOT, "other.txt", b"from another writer");
    assert!(other.view.wait_until_committed(Duration::from_secs(10)));
    let id = m.view.create_file(ROOT, "big.bin", false).unwrap().id;
    let piece = bytes(5, 256 * KIB);
    for i in 0..5 {
        m.view.write(id, (i * 256 * KIB) as u64, &piece).unwrap();
    }

    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
    let m = m.remount();
    assert_eq!(m.names(ROOT), ["big.bin", "other.txt"]);
    assert_eq!(m.contents("big.bin").len(), 5 * 256 * KIB);
}

#[test]
fn memory_pressure_lowers_the_pending_cap_and_calm_restores_it() {
    let m = mount_capped(MIB as u64);
    m.store.permit(Some(0));
    let id = m.view.create_file(ROOT, "big.bin", false).unwrap().id;
    let piece = bytes(9, 256 * KIB);
    for i in 0..3 {
        m.view.write(id, (i * 256 * KIB) as u64, &piece).unwrap();
    }
    assert_eq!(m.view.status().pending_cap, MIB as u64);

    m.view.set_memory_pressure(MemoryPressure::Warn);
    assert_eq!(m.view.status().pending_cap, (512 * KIB) as u64, "halved");
    let writer = {
        let view = Arc::clone(&m.view);
        let piece = piece.clone();
        std::thread::spawn(move || view.write(id, (3 * 256 * KIB) as u64, &piece))
    };
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !writer.is_finished(),
        "768 KiB are Pending, so a write that fit under 1 MiB now waits"
    );

    m.view.set_memory_pressure(MemoryPressure::Critical);
    assert_eq!(m.view.status().pending_cap, (256 * KIB) as u64, "the floor");

    m.view.set_memory_pressure(MemoryPressure::Normal);
    writer
        .join()
        .unwrap()
        .expect("room again, so the write goes through");
    assert_eq!(m.view.status().pending_cap, MIB as u64);
    m.store.permit(None);
    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
}

#[test]
fn memory_pressure_shrinks_the_read_cache_and_the_drive_keeps_working() {
    let reader = ReaderConfig {
        cache_bytes: 16 * MIB as u64,
        cache_floor: 0,
        ..capped(MIB as u64)
    };
    let m = mount_new(quick());
    let content = bytes(21, 3 * MIB + 99);
    m.save(ROOT, "film.bin", &content);
    let m = m.remount_with(reader);
    assert_eq!(m.contents("film.bin"), content);
    assert_eq!(m.view.status().cache_capacity, 16 * MIB as u64);

    // Read again: every Chunk comes from the cache.
    m.store.inner.reset_fetch_log();
    assert_eq!(m.contents("film.bin"), content);
    assert!(
        m.store.inner.fetched_segments().is_empty(),
        "a warm read fetches nothing"
    );

    m.view.set_memory_pressure(MemoryPressure::Warn);
    assert_eq!(m.view.status().cache_capacity, 8 * MIB as u64, "halved");
    m.view.set_memory_pressure(MemoryPressure::Critical);
    assert_eq!(m.view.status().cache_capacity, 0, "the floor");

    m.store.inner.reset_fetch_log();
    assert_eq!(m.contents("film.bin"), content, "reads still work");
    assert!(
        !m.store.inner.fetched_segments().is_empty(),
        "the Chunks were evicted, so this read went back to 0G"
    );
    m.save(ROOT, "after.txt", b"still saving");
    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
    assert_eq!(m.contents("after.txt"), b"still saving");
}

#[test]
fn the_pending_cap_is_an_eighth_of_ram_between_256_mib_and_1_gib() {
    const GIB: u64 = 1024 * 1024 * 1024;
    assert_eq!(
        pending_cap(4 * GIB),
        512 * MIB as u64,
        "RAM/8 inside the range"
    );
    assert_eq!(pending_cap(8 * GIB), GIB, "8 GiB gives exactly 1 GiB");
    assert_eq!(
        pending_cap(2 * GIB),
        256 * MIB as u64,
        "a small Mac gets the floor"
    );
    assert_eq!(pending_cap(64 * GIB), GIB, "a big Mac gets the ceiling");
}

#[test]
fn a_read_only_view_refuses_every_change_and_still_reads() {
    let m = mount_new(quick());
    let docs = m.view.mkdir(ROOT, "docs").unwrap().id;
    m.save(docs, "a.txt", b"agent, read this");
    assert!(m.view.wait_until_committed(Duration::from_secs(10)));
    m.committer.stop();
    let view = DriveView::new(
        Arc::clone(&m.store),
        &m.drive,
        m.heads.get(),
        ReaderConfig::default(),
    )
    .read_only();
    let docs = view.lookup(ROOT, "docs").unwrap();
    let file = view.lookup(docs, "a.txt").unwrap();

    let refused = [
        view.write(file, 0, b"x").map(drop),
        view.set_attr(file, Some(0), None).map(drop),
        view.create_file(docs, "b.txt", false).map(drop),
        view.mkdir(ROOT, "more").map(drop),
        view.remove(docs, "a.txt"),
        view.rename(docs, "a.txt", ROOT, "moved.txt"),
    ];

    for result in refused {
        assert!(matches!(result, Err(Error::ReadOnly)), "{result:?}");
    }
    assert!(view.is_read_only());
    assert_eq!(
        view.read(file, 0, 4096).unwrap(),
        (b"agent, read this".to_vec(), true)
    );
    assert!(!view.status().pending, "nothing became Pending");
}
