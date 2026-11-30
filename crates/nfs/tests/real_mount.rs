//! Tests through a real loopback NFS mount (issue #10): the macOS NFS client, Finder's
//! metadata files and `git` against a Drive kept in the in-RAM fake 0G, with no Coordinator.
//!
//! They are ignored by default. Mounting can set off macOS's network-volume prompt
//! (ADR-0001), and `git clone` needs `git` on the `PATH`. Run them by hand, one at a time:
//!
//! ```sh
//! cargo test -p slashfs-nfs --test real_mount -- --ignored --test-threads=1
//! ```
//!
//! A remount here is what `slashfs unmount` and `slashfs mount` do: unmount, wait until
//! everything is Committed, then serve a fresh view from the new Head with nothing kept
//! in RAM.

#![cfg(target_os = "macos")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::{DriveView, ReaderConfig};
use slashfs_core::{CommitConfig, CommitRecord, Committer, Drive, Error, Head, HeadStore};
use slashfs_nfs::DriveFs;
use slashfs_nfs::mount;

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
}

/// One mount of the Drive: its view, its Committer, the NFS server and the mountpoint.
struct Mount {
    view: Arc<DriveView<FakeStorage>>,
    committer: Option<Committer<FakeStorage>>,
    runtime: Option<tokio::runtime::Runtime>,
    dir: PathBuf,
    mounted: bool,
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
        let view = Arc::new(DriveView::new(
            Arc::clone(&backend.store),
            &backend.drive,
            backend.heads.get(),
            ReaderConfig::default(),
        ));
        let committer = Committer::start(
            Arc::clone(&view),
            Arc::clone(&backend.heads) as Arc<dyn HeadStore>,
            quick(),
        )
        .expect("start the Committer");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("start a runtime");
        let tag: String = backend.drive.id[..4]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let export = mount::export_name(&format!("test{tag}"));
        let source = mount::source(&export);
        let fs = DriveFs::new(Arc::clone(&view));
        runtime.block_on(async {
            let mut listener = NFSTcpListener::bind("127.0.0.1:0", fs)
                .await
                .expect("bind the NFS server");
            listener.with_export_name(&export);
            let port = listener.get_listen_port();
            tokio::spawn(async move { listener.handle_forever().await });
            mount::mount(&source, port, dir).await.expect("mount_nfs");
        });
        Self {
            view,
            committer: Some(committer),
            runtime: Some(runtime),
            dir: dir.to_path_buf(),
            mounted: true,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    /// Waits until everything saved so far is Committed, and returns the last Commit.
    fn settle(&self) -> Option<CommitRecord> {
        // Let the client push what it still holds, then let the Committer catch up.
        sync();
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
        if !self.mounted {
            return;
        }
        let give_up = Instant::now() + Duration::from_secs(10);
        loop {
            match mount::unmount(&self.dir, false) {
                Ok(()) => break,
                Err(e) if Instant::now() >= give_up => panic!("umount: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(250)),
            }
        }
        self.mounted = false;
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
        if self.mounted {
            let _ = mount::unmount(&self.dir, true);
        }
        if let Some(committer) = self.committer.take() {
            committer.stop();
        }
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

/// Flushes every file system's unwritten data, the Drive's included.
fn sync() {
    let status = Command::new("/bin/sync").status().expect("run sync");
    assert!(status.success());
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
#[ignore = "mounts over loopback NFS; run by hand"]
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

/// A Finder tag ("Red"), as Finder stores it: a binary property list of tag names in the
/// `com.apple.metadata:_kMDItemUserTags` extended attribute.
const RED_TAG: &str = "62706c6973743030a101555265640a36080a00000000000001010000000000000002\
                       00000000000000000000000000000010";
const TAGS_XATTR: &str = "com.apple.metadata:_kMDItemUserTags";

#[test]
#[ignore = "mounts over loopback NFS; run by hand"]
fn a_finder_tag_set_on_a_file_is_still_there_after_a_remount() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());
    fs::write(m.path("tagged.txt"), b"tag me").unwrap();

    run(
        dir.path(),
        "xattr",
        &["-wx", TAGS_XATTR, RED_TAG, "tagged.txt"],
    );

    let m = m.remount(&backend);
    let tag = run(dir.path(), "xattr", &["-px", TAGS_XATTR, "tagged.txt"]);
    let tag: String = tag.chars().filter(char::is_ascii_hexdigit).collect();
    assert_eq!(tag.to_lowercase(), RED_TAG);
    assert_eq!(fs::read(m.path("tagged.txt")).unwrap(), b"tag me");
    // The AppleDouble file that holds the tag is stored, but not listed.
    assert!(m.path("._tagged.txt").exists());
    assert_eq!(names(dir.path()), ["tagged.txt"]);
}

#[test]
#[ignore = "mounts over loopback NFS; run by hand"]
fn deleting_truncating_and_removing_tagged_folders_through_the_mount_survive_a_remount() {
    let backend = Backend::new();
    let dir = tempfile::tempdir().unwrap();
    let m = Mount::new(&backend, dir.path());
    fs::write(m.path("gone.txt"), b"delete me").unwrap();
    fs::write(m.path("cut.bin"), vec![7u8; 3 * 1024 * 1024]).unwrap();
    fs::write(m.path("emptied.txt"), b"soon empty").unwrap();
    fs::create_dir_all(m.path("tree/branch")).unwrap();
    fs::write(m.path("tree/branch/leaf.txt"), b"leaf").unwrap();
    fs::create_dir(m.path("empty")).unwrap();
    // Tagged, so the folder being removed holds AppleDouble files a listing leaves out.
    for tagged in ["tree/branch/leaf.txt", "tree/branch", "gone.txt"] {
        run(dir.path(), "xattr", &["-wx", TAGS_XATTR, RED_TAG, tagged]);
    }
    let m = m.remount(&backend);
    assert!(m.path("tree/._branch").exists());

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
#[ignore = "mounts over loopback NFS; run by hand"]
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
#[ignore = "mounts over loopback NFS; run by hand"]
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
    std::io::Read::read_to_string(&mut original, &mut old).unwrap();
    assert_eq!(
        old, "first draft",
        "the open original still reads as it was"
    );
    assert_eq!(fs::read(m.path("notes.md")).unwrap(), b"final version");
    drop(original);

    let m = m.remount(&backend);
    // Nothing is left over from the save, such as the client's `.nfs` file for the
    // original it had open.
    assert_eq!(names(dir.path()), ["notes.md"]);
    assert_eq!(fs::read(m.path("notes.md")).unwrap(), b"final version");
}
