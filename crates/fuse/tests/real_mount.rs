//! Tests through a real FUSE mount (issue #85): the Linux kernel's FUSE client, `git` and the
//! usual file calls against a Drive kept in the in-RAM fake 0G, with no Coordinator.
//!
//! They are ignored by default, like the NFS ones: they need `/dev/fuse`, permission to
//! mount (root, or `fusermount3` from the fuse3 package) and `git` on the `PATH`. CI runs
//! them in the `rust-linux` job. Run them by hand with:
//!
//! ```sh
//! cargo test -p slashfs-fuse --test real_mount -- --ignored --test-threads=1
//! ```
//!
//! A remount here is what `slashfs unmount` and `slashfs mount` do: unmount, wait until
//! everything is Committed, then serve a fresh view from the new Head with nothing kept
//! in RAM.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::{DriveView, Heard, ReaderConfig};
use slashfs_core::{CommitConfig, CommitRecord, Committer, Drive, Error, Head, HeadStore};
use slashfs_fuse::mount::{self, Served, State};

/// The Drive's Head as its Durable Object keeps it: moved only by compare-and-swap.
#[derive(Default)]
struct Heads(Mutex<Option<Head>>);

impl Heads {
    fn get(&self) -> Option<Head> {
        *self.0.lock().unwrap()
    }
}

impl HeadStore for Heads {
    fn move_head(
        &self,
        _drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        _generation: u32,
    ) -> slashfs_core::Result<()> {
        let mut current = self.0.lock().unwrap();
        if *current != expected {
            return Err(Error::HeadMoved { current: *current });
        }
        *current = Some(head);
        Ok(())
    }

    fn newest_keys(
        &self,
        _drive_id: &[u8; 32],
    ) -> slashfs_core::Result<slashfs_core::crypto::DriveKeys> {
        Err(Error::Internal(
            "this Drive never gets a new Drive Key Generation",
        ))
    }
}

/// A Drive that outlives its mounts.
struct Backend {
    store: Arc<FakeStorage>,
    heads: Arc<Heads>,
    drive: Drive,
}

impl Backend {
    fn new() -> Self {
        Self {
            store: Arc::new(FakeStorage::default()),
            heads: Arc::new(Heads::default()),
            drive: Drive::generate(),
        }
    }

    fn tag(&self) -> String {
        let tag: String = self.drive.id[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("test{tag}")
    }
}

/// One mount of the Drive: its view, its Committer, the FUSE session and the mountpoint.
struct Mount {
    view: Arc<DriveView<FakeStorage>>,
    committer: Option<Committer<FakeStorage>>,
    served: Option<Served>,
    dir: PathBuf,
}

/// Commits after half a second of quiet, so the tests do not wait SPEC's 2 s.
fn quick() -> CommitConfig {
    CommitConfig {
        idle: Duration::from_millis(500),
        retry: Duration::from_millis(100),
        ..CommitConfig::default()
    }
}

impl Mount {
    /// Serves the Drive as of its Head and mounts it at `dir`.
    fn new(backend: &Backend, dir: &Path) -> Self {
        Self::with(backend, dir, false)
    }

    /// [`Mount::new`], read-only if `read_only`, as a read-only Agent's mount is.
    fn with(backend: &Backend, dir: &Path, read_only: bool) -> Self {
        let mut view = DriveView::new(
            Arc::clone(&backend.store),
            &backend.drive,
            backend.heads.get(),
            ReaderConfig::default(),
        );
        if read_only {
            view = view.read_only();
        }
        let view = Arc::new(view);
        let committer = Committer::start(
            Arc::clone(&view),
            Arc::clone(&backend.heads) as Arc<dyn HeadStore>,
            quick(),
        )
        .expect("start the Committer");
        let served = mount::serve(Arc::clone(&view), &backend.tag(), dir).expect("mount");
        Self {
            view,
            committer: Some(committer),
            served: Some(served),
            dir: dir.to_path_buf(),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    /// Waits until everything saved so far is Committed, and returns the last Commit.
    fn settle(&self) -> Option<CommitRecord> {
        assert!(
            self.view.wait_until_committed(Duration::from_secs(60)),
            "{:?}",
            self.view.status()
        );
        self.view.status().last_commit
    }

    /// Unmounts, Commits everything Pending, and mounts the Drive again from its Head.
    fn remount(mut self, backend: &Backend) -> Self {
        self.unmount();
        let dir = self.dir.clone();
        drop(self);
        Self::new(backend, &dir)
    }

    fn unmount(&mut self) {
        let Some(served) = self.served.take() else {
            return;
        };
        let give_up = Instant::now() + Duration::from_secs(10);
        loop {
            match mount::unmount(&self.dir, false) {
                Ok(()) => break,
                Err(e) if Instant::now() >= give_up => panic!("unmount: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(250)),
            }
        }
        assert_eq!(served.state().unwrap(), State::Unmounted);
        drop(served);
        if let Some(committer) = &self.committer {
            committer.drain();
        }
        assert!(
            self.view.wait_until_committed(Duration::from_secs(60)),
            "{:?}",
            self.view.status()
        );
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        if self.served.is_some() {
            let _ = mount::unmount(&self.dir, true);
            drop(self.served.take());
        }
        if let Some(committer) = self.committer.take() {
            committer.stop();
        }
    }
}

fn run(dir: &Path, program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("run {program}: {e}"));
    assert!(
        output.status.success(),
        "{program} {args:?} failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// This repository, which the `git clone` test copies.
fn this_repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn a_git_clone_into_the_drive_has_a_clean_status_after_a_remount() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());

    let started = Instant::now();
    let source = format!("file://{}", this_repo().display());
    run(
        dir.path(),
        "git",
        &["clone", "--quiet", "--no-local", &source, "repo"],
    );
    eprintln!("git clone took {:?}", started.elapsed());
    let repo = m.path("repo");
    assert_eq!(run(&repo, "git", &["status", "--porcelain"]), "");

    let m = m.remount(&backend);
    let repo = m.path("repo");
    assert_eq!(run(&repo, "git", &["status", "--porcelain"]), "");
    run(&repo, "git", &["fsck", "--no-progress"]);
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn the_drive_shows_in_the_mount_table_as_a_slashfs_fuse_mount() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());

    let listed = mount::mounted_at(dir.path()).unwrap().expect("listed");

    assert!(listed.is_drive(), "{listed:?}");
    // `fuse.slashfs` through `fusermount3`; plain `fuse` when root mounts with mount(2).
    assert!(
        ["fuse", "fuse.slashfs"].contains(&listed.fs_type.as_str()),
        "{listed:?}"
    );
    assert_eq!(mount::drive_tag_of(&listed.source), Some(&*backend.tag()));
    assert_eq!(m.served.as_ref().unwrap().state().unwrap(), State::Mounted);
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn deleting_truncating_and_removing_folders_through_the_mount_survive_a_remount() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());
    fs::write(m.path("gone.txt"), b"delete me").unwrap();
    fs::write(m.path("cut.bin"), vec![7u8; 3 * 1024 * 1024]).unwrap();
    fs::write(m.path("emptied.txt"), b"soon empty").unwrap();
    fs::create_dir_all(m.path("tree/branch")).unwrap();
    fs::write(m.path("tree/branch/leaf.txt"), b"leaf").unwrap();
    fs::create_dir(m.path("empty")).unwrap();
    let m = m.remount(&backend);

    fs::remove_file(m.path("gone.txt")).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(m.path("cut.bin"))
        .unwrap()
        .set_len(1000)
        .unwrap();
    fs::write(m.path("emptied.txt"), b"").unwrap();
    fs::remove_dir_all(m.path("tree")).unwrap();
    fs::remove_dir(m.path("empty")).unwrap();

    let m = m.remount(&backend);
    assert_eq!(names(dir.path()), ["cut.bin", "emptied.txt"]);
    assert_eq!(fs::read(m.path("cut.bin")).unwrap(), vec![7u8; 1000]);
    assert_eq!(fs::read(m.path("emptied.txt")).unwrap(), b"");
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn moving_a_folder_of_many_files_through_the_mount_is_one_commit_with_no_file_content() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());
    fs::create_dir_all(m.path("photos/2026")).unwrap();
    fs::create_dir(m.path("archive")).unwrap();
    for i in 0..300 {
        fs::write(
            m.path(&format!("photos/2026/img-{i:03}.jpg")),
            format!("photo {i}").repeat(100),
        )
        .unwrap();
    }
    m.settle().expect("a Commit landed");
    let commits = backend.store.commits().len();

    fs::rename(m.path("photos"), m.path("archive/old photos")).unwrap();

    let last = m.settle().unwrap();
    assert_eq!(backend.store.commits().len(), commits + 1);
    assert_eq!(last.new_chunks, 0, "{last:?}");
    // The root and `archive`: the moved folder and its files stay where they are.
    assert_eq!(last.nodes, 2, "{last:?}");
    let m = m.remount(&backend);
    assert_eq!(names(dir.path()), ["archive"]);
    assert_eq!(names(&m.path("archive/old photos/2026")).len(), 300);
    assert_eq!(
        fs::read_to_string(m.path("archive/old photos/2026/img-123.jpg")).unwrap(),
        "photo 123".repeat(100)
    );
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn a_save_renamed_over_an_open_original_keeps_it_readable_and_leaves_nothing_behind() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());
    fs::write(m.path("notes.md"), b"first draft").unwrap();
    let m = m.remount(&backend);

    // An app that still has the original open while it saves, as editors do.
    let mut original = fs::File::open(m.path("notes.md")).unwrap();
    fs::write(m.path(".notes.md.swp"), b"final version").unwrap();
    fs::rename(m.path(".notes.md.swp"), m.path("notes.md")).unwrap();

    let mut old = String::new();
    original.read_to_string(&mut old).unwrap();
    assert_eq!(
        old, "first draft",
        "the open original still reads as it was"
    );
    assert_eq!(fs::read(m.path("notes.md")).unwrap(), b"final version");
    assert_eq!(names(dir.path()), ["notes.md"]);
    drop(original);

    let m = m.remount(&backend);
    // Nothing is left over from the save, such as the hidden name the original had while
    // it was open.
    assert_eq!(names(dir.path()), ["notes.md"]);
    assert_eq!(fs::read(m.path("notes.md")).unwrap(), b"final version");
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn a_file_removed_while_open_can_still_be_read_and_written_until_it_closes() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());
    fs::create_dir(m.path("tmp")).unwrap();
    fs::write(m.path("tmp/scratch"), b"kept while open").unwrap();

    let mut open = fs::OpenOptions::new()
        .read(true)
        .append(true)
        .open(m.path("tmp/scratch"))
        .unwrap();
    fs::remove_file(m.path("tmp/scratch")).unwrap();
    // Its folder empties, as it would on a local disk.
    fs::remove_dir(m.path("tmp")).unwrap();
    open.write_all(b", and more").unwrap();
    open.seek(SeekFrom::Start(0)).unwrap();
    let mut read = String::new();
    open.read_to_string(&mut read).unwrap();

    assert_eq!(read, "kept while open, and more");
    assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
    drop(open);
    let m = m.remount(&backend);
    assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
    drop(m);
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn a_read_only_mount_reads_and_refuses_every_change_with_erofs() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());
    fs::write(m.path("readme.txt"), b"read me").unwrap();
    let mut m = m.remount(&backend);
    m.unmount();
    drop(m);
    let m = Mount::with(&backend, dir.path(), true);

    assert_eq!(fs::read(m.path("readme.txt")).unwrap(), b"read me");
    for change in [
        fs::write(m.path("new.txt"), b"no"),
        fs::write(m.path("readme.txt"), b"no"),
        fs::remove_file(m.path("readme.txt")),
        fs::create_dir(m.path("folder")),
    ] {
        let err = change.expect_err("refused");
        assert_eq!(err.raw_os_error(), Some(libc::EROFS), "{err}");
    }
    assert_eq!(
        fs::rename(m.path("readme.txt"), m.path("moved.txt"))
            .unwrap_err()
            .kind(),
        ErrorKind::ReadOnlyFilesystem
    );
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn unmounting_a_drive_with_a_file_open_is_refused_unless_forced() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let mut m = Mount::new(&backend, dir.path());
    fs::write(m.path("open.txt"), b"busy").unwrap();
    let open = fs::File::open(m.path("open.txt")).unwrap();

    let busy = mount::unmount(dir.path(), false).unwrap_err();

    assert_eq!(busy.raw_os_error(), Some(libc::EBUSY), "{busy}");
    mount::unmount(dir.path(), true).unwrap();
    assert_eq!(
        m.served.as_ref().unwrap().state().unwrap(),
        State::Unmounted
    );
    drop(open);
    m.served = None;
    m.settle();
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's rust-linux job"]
fn a_file_another_writer_changes_reads_anew_through_the_mount_even_while_open() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());
    fs::write(m.path("shared.txt"), b"first!").unwrap();
    m.settle().expect("a Commit landed");
    let mut open = fs::File::open(m.path("shared.txt")).unwrap();
    let mut read = String::new();
    open.read_to_string(&mut read).unwrap();
    assert_eq!(read, "first!");

    // Another writer, with a view of its own, changes the file to the same size and
    // Commits; Live Sync then tells this mount what the Head is, as it does once the
    // mount's own Commit has landed.
    let other = Arc::new(DriveView::new(
        Arc::clone(&backend.store),
        &backend.drive,
        backend.heads.get(),
        ReaderConfig::default(),
    ));
    let committer = Committer::start(
        Arc::clone(&other),
        Arc::clone(&backend.heads) as Arc<dyn HeadStore>,
        quick(),
    )
    .unwrap();
    let id = other.lookup(other.root(), "shared.txt").unwrap();
    other.write(id, 0, b"second").unwrap();
    committer.drain();
    assert!(other.wait_until_committed(Duration::from_secs(30)));
    committer.stop();
    m.view.follow(Heard::Current(backend.heads.get())).unwrap();
    // Once the kernel's cached attributes expire.
    std::thread::sleep(Duration::from_millis(1500));

    // Through the handle opened before, first: a fresh open would drop the cached pages
    // anyway.
    open.seek(SeekFrom::Start(0)).unwrap();
    read.clear();
    open.read_to_string(&mut read).unwrap();
    assert_eq!(read, "second", "the open file reads the new version");
    assert_eq!(fs::read(m.path("shared.txt")).unwrap(), b"second");
}
