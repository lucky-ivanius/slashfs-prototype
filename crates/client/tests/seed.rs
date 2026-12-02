use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use slashfs_client::drives::{self, HeadDirectory, LiveConnection, NamedDrive};
use slashfs_client::generations::SealedKeys;
use slashfs_client::keys::MasterKeys;
use slashfs_client::seed::{self, SeedProgress, file_count, read_folder, seed_drive};
use slashfs_client::testing::{FakeDirectory, MemorySecrets};
use slashfs_core::coordinator::NewGeneration;
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::{Head, SourceDir};

fn new_mac() -> MasterKeys {
    Arc::new(MemorySecrets::default()).master_keys()
}

fn folder(files: &[(&str, &[u8])]) -> SourceDir {
    let mut dir = SourceDir::new();
    for (name, bytes) in files {
        dir.insert_file(*name, bytes.to_vec());
    }
    dir
}

/// The Drive with the Slug "drive" in the personal Workspace, as it is now
fn reopen(directory: &FakeDirectory, keys: &MasterKeys) -> NamedDrive {
    drives::open(directory, keys, None, "drive").unwrap()
}

#[test]
fn after_init_and_seed_the_drive_opens_by_its_slug_with_the_seeded_head() {
    let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
    let made = drives::init(&directory, &keys, "Drive").unwrap();

    let head = seed_drive(
        &store,
        &directory,
        &made,
        &folder(&[("a.txt", b"hello")]),
        |_| {},
    )
    .unwrap();

    let opened = reopen(&directory, &keys);
    assert_eq!(opened.head, Some(head));
    let read = slashfs_core::cat(&store, &opened.drive, head, "a.txt").unwrap();
    assert_eq!(read, b"hello");
}

#[test]
fn a_seed_reports_how_many_files_it_commits_then_that_it_verifies() {
    let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
    let made = drives::init(&directory, &keys, "Drive").unwrap();
    let mut source = folder(&[("a.txt", b"one"), ("b.txt", b"two")]);
    source.insert_dir("docs", folder(&[("c.txt", b"three")]));
    let mut seen = Vec::new();

    seed_drive(&store, &directory, &made, &source, |p| seen.push(p)).unwrap();

    assert_eq!(
        seen,
        [
            SeedProgress::Committing { files: 3 },
            SeedProgress::Verifying
        ]
    );
}

#[test]
fn a_second_seed_moves_the_head_on_from_the_first() {
    let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
    let made = drives::init(&directory, &keys, "Drive").unwrap();
    let first = seed_drive(
        &store,
        &directory,
        &made,
        &folder(&[("a.txt", b"one")]),
        |_| {},
    )
    .unwrap();

    let second = seed_drive(
        &store,
        &directory,
        &reopen(&directory, &keys),
        &folder(&[("a.txt", b"two")]),
        |_| {},
    )
    .unwrap();

    assert_ne!(second, first);
    let opened = reopen(&directory, &keys);
    assert_eq!(opened.head, Some(second));
    assert_eq!(
        slashfs_core::cat(&store, &opened.drive, second, "a.txt").unwrap(),
        b"two"
    );
}

struct RacedDirectory<'a> {
    inner: &'a FakeDirectory,
    store: &'a FakeStorage,
    keys: &'a MasterKeys,
    raced: AtomicBool,
}

impl HeadDirectory for RacedDirectory<'_> {
    fn head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>> {
        self.inner.head(drive_id)
    }

    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()> {
        if !self.raced.swap(true, Ordering::SeqCst) {
            let other = drives::open(self.inner, self.keys, None, "drive")?;
            let mut saved = SourceDir::new();
            saved.insert_file("a.txt", b"one".to_vec());
            saved.insert_file("theirs.txt", b"saved on another Mac".to_vec());
            let theirs = slashfs_core::seed(self.store, &other.drive, &saved, other.head)?;
            self.inner
                .move_head(drive_id, other.head, theirs, generation)?;
        }
        self.inner.move_head(drive_id, expected, head, generation)
    }

    fn sealed_keys(&self, drive_id: &[u8; 32]) -> Result<SealedKeys> {
        self.inner.sealed_keys(drive_id)
    }

    fn add_generation(&self, drive_id: &[u8; 32], generation: &NewGeneration) -> Result<()> {
        self.inner.add_generation(drive_id, generation)
    }

    fn live_sync(&self, drive_id: &[u8; 32]) -> Result<Box<dyn LiveConnection>> {
        self.inner.live_sync(drive_id)
    }
}

#[test]
fn a_seed_while_another_mac_writes_to_the_drive_merges_with_what_it_saved() {
    let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
    let made = drives::init(&directory, &keys, "Drive").unwrap();
    seed_drive(
        &store,
        &directory,
        &made,
        &folder(&[("a.txt", b"one")]),
        |_| {},
    )
    .unwrap();
    let raced = RacedDirectory {
        inner: &directory,
        store: &store,
        keys: &keys,
        raced: AtomicBool::new(false),
    };

    let head = seed_drive(
        &store,
        &raced,
        &reopen(&directory, &keys),
        &folder(&[("a.txt", b"two")]),
        |_| {},
    )
    .unwrap();

    let opened = reopen(&directory, &keys);
    assert_eq!(opened.head, Some(head));
    assert_eq!(
        slashfs_core::cat(&store, &opened.drive, head, "a.txt").unwrap(),
        b"two"
    );
    assert_eq!(
        slashfs_core::cat(&store, &opened.drive, head, "theirs.txt").unwrap(),
        b"saved on another Mac"
    );
}

#[test]
fn a_source_folder_is_read_with_its_subfolders() {
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("a.txt"), b"hello").unwrap();
    std::fs::create_dir(source.path().join("docs")).unwrap();
    std::fs::write(source.path().join("docs").join("b.txt"), b"nested").unwrap();

    let read = read_folder(source.path(), |_| {}).unwrap();

    let mut want = folder(&[("a.txt", b"hello")]);
    want.insert_dir("docs", folder(&[("b.txt", b"nested")]));
    assert_eq!(read, want);
    assert_eq!(file_count(&read), 2);
}

#[test]
#[cfg(unix)]
fn symlinks_in_a_source_folder_are_skipped_and_reported() {
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("a.txt"), b"hello").unwrap();
    let link = source.path().join("link.txt");
    std::os::unix::fs::symlink(source.path().join("a.txt"), &link).unwrap();
    let mut skipped = Vec::new();

    let read = read_folder(source.path(), |path| skipped.push(path.to_path_buf())).unwrap();

    assert_eq!(read, folder(&[("a.txt", b"hello")]));
    assert_eq!(skipped, [link]);
}

#[test]
fn a_source_that_is_not_a_folder_is_refused_by_its_path() {
    let source = tempfile::tempdir().unwrap();
    let file = source.path().join("a.txt");
    std::fs::write(&file, b"hello").unwrap();
    let missing = source.path().join("missing");

    for path in [&file, &missing] {
        let err = format!("{:#}", read_folder(path, |_| {}).unwrap_err());

        assert!(err.contains(&path.display().to_string()), "{err}");
    }
}

#[test]
fn the_files_a_seed_would_commit_are_listed_with_their_sizes_sorted_by_path() {
    let mut source = folder(&[("zebra.txt", b"12345"), ("a.txt", b"")]);
    let mut docs = folder(&[("b.md", b"abc")]);
    docs.insert_dir("deep", folder(&[("c.bin", &[0u8; 1000])]));
    source.insert_dir("docs", docs);
    source.insert_dir("empty", SourceDir::new());

    let listed = seed::files(&source);

    assert_eq!(
        listed,
        [
            ("a.txt".to_string(), 0),
            ("docs/b.md".to_string(), 3),
            ("docs/deep/c.bin".to_string(), 1000),
            ("zebra.txt".to_string(), 5),
        ]
    );
}
