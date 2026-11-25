//! Tests for several writers on one Drive (issue #79, SPEC §5.6, ADR-0014). Each writer
//! mounts the Drive through its own view and Committer, against one in-RAM fake 0G and a
//! fake Coordinator that moves the Head by compare-and-swap only, as the Drive's Durable
//! Object does. A Commit that loses the swap merges path by path and tries again.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::{DriveView, NodeId, ROOT, ReaderConfig};
use slashfs_core::{
    CommitConfig, Committer, Drive, Error, Head, HeadStore, Result, SourceDir, land, seed,
};

/// The Drive's Durable Object: its Head, moved by compare-and-swap.
#[derive(Default)]
struct Coordinator {
    head: Mutex<Option<Head>>,
    /// How many swaps lost because another writer moved the Head first.
    lost: Mutex<usize>,
}

impl Coordinator {
    fn head(&self) -> Option<Head> {
        *self.head.lock().unwrap()
    }
}

impl HeadStore for Coordinator {
    fn move_head(
        &self,
        _drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        _generation: u32,
    ) -> Result<()> {
        let mut current = self.head.lock().unwrap();
        if *current != expected {
            *self.lost.lock().unwrap() += 1;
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

/// One writer with the Drive mounted.
struct Writer {
    view: Arc<DriveView<FakeStorage>>,
    committer: Committer<FakeStorage>,
}

/// A Drive, its 0G and its Coordinator.
struct Fixture {
    store: Arc<FakeStorage>,
    coordinator: Arc<Coordinator>,
    drive: Drive,
}

impl Fixture {
    fn new() -> Self {
        Self {
            store: Arc::new(FakeStorage::new()),
            coordinator: Arc::default(),
            drive: Drive::generate(),
        }
    }

    /// Mounts the Drive as of the Head the Coordinator has now, as a mount does.
    fn mount(&self) -> Writer {
        let view = Arc::new(DriveView::new(
            Arc::clone(&self.store),
            &self.drive,
            self.coordinator.head(),
            ReaderConfig::default(),
        ));
        let committer = Committer::start(
            Arc::clone(&view),
            Arc::clone(&self.coordinator) as Arc<dyn HeadStore>,
            CommitConfig {
                idle: Duration::from_millis(20),
                retry: Duration::from_millis(20),
                ..CommitConfig::default()
            },
        )
        .unwrap();
        Writer { view, committer }
    }

    /// Mounts the Drive afresh and lists every file and folder in it, with each file's
    /// content.
    fn contents(&self) -> Vec<(String, Option<Vec<u8>>)> {
        let reader = self.mount();
        let mut out = Vec::new();
        reader.walk(ROOT, "", &mut out);
        reader.unmount();
        out
    }
}

impl Writer {
    /// The node at slash-separated `path`.
    fn node(&self, path: &str) -> NodeId {
        path.split('/')
            .fold(ROOT, |dir, name| self.view.lookup(dir, name).unwrap())
    }

    /// Saves `content` as the whole of file `path`, making it if needed. Its folder must
    /// exist.
    fn save(&self, path: &str, content: &[u8]) {
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (self.node(dir), name),
            None => (ROOT, path),
        };
        let id = self.view.create_file(dir, name, false).unwrap().id;
        self.view.set_attr(id, Some(0), None).unwrap();
        self.view.write(id, 0, content).unwrap();
    }

    fn mkdir(&self, path: &str) {
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (self.node(dir), name),
            None => (ROOT, path),
        };
        self.view.mkdir(dir, name).unwrap();
    }

    fn remove(&self, path: &str) {
        let (dir, name) = match path.rsplit_once('/') {
            Some((dir, name)) => (self.node(dir), name),
            None => (ROOT, path),
        };
        self.view.remove(dir, name).unwrap();
    }

    fn rename(&self, from: &str, to: &str) {
        self.view.rename(ROOT, from, ROOT, to).unwrap();
    }

    /// Waits until everything saved here is Committed.
    fn commit(&self) {
        assert!(
            self.view.wait_until_committed(Duration::from_secs(10)),
            "{:?}",
            self.view.status()
        );
    }

    fn unmount(self) {
        self.commit();
        self.committer.stop();
    }

    fn walk(&self, dir: NodeId, prefix: &str, out: &mut Vec<(String, Option<Vec<u8>>)>) {
        let mut entries = self.view.list(dir).unwrap();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in entries {
            let path = format!("{prefix}{}", entry.name);
            match entry.attr.kind {
                slashfs_core::view::NodeKind::File => {
                    let (bytes, _) = self.view.read(entry.attr.id, 0, 1 << 20).unwrap();
                    out.push((path, Some(bytes)));
                }
                slashfs_core::view::NodeKind::Dir => {
                    out.push((path.clone(), None));
                    self.walk(entry.attr.id, &format!("{path}/"), out);
                }
            }
        }
    }
}

fn file(path: &str, content: &[u8]) -> (String, Option<Vec<u8>>) {
    (path.to_string(), Some(content.to_vec()))
}

fn folder(path: &str) -> (String, Option<Vec<u8>>) {
    (path.to_string(), None)
}

/// A Drive that already holds `files`, Committed from one writer that has unmounted.
fn drive_with(files: &[(&str, &[u8])]) -> Fixture {
    let fixture = Fixture::new();
    let writer = fixture.mount();
    for (path, content) in files {
        if let Some((dir, _)) = path.rsplit_once('/')
            && writer.view.lookup(ROOT, dir).is_err()
        {
            writer.mkdir(dir);
        }
        writer.save(path, content);
    }
    writer.unmount();
    fixture
}

#[test]
fn two_writers_save_different_files_at_once_and_a_third_mount_sees_both() {
    let fixture = Fixture::new();
    let a = fixture.mount();
    let b = fixture.mount();

    a.save("from-a.txt", b"written by A");
    b.save("from-b.txt", b"written by B");
    a.unmount();
    b.unmount();

    assert_eq!(
        fixture.contents(),
        [
            file("from-a.txt", b"written by A"),
            file("from-b.txt", b"written by B")
        ]
    );
    assert!(*fixture.coordinator.lost.lock().unwrap() >= 1);
}

#[test]
fn when_both_save_one_file_the_commit_that_lands_last_wins() {
    let fixture = drive_with(&[("notes.md", b"base")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.save("notes.md", b"from A");
    a.commit();
    b.save("notes.md", b"from B, later");
    b.commit();

    assert_eq!(fixture.contents(), [file("notes.md", b"from B, later")]);
}

#[test]
fn an_edit_that_lands_after_a_delete_brings_the_file_back_edited() {
    let fixture = drive_with(&[("notes.md", b"base"), ("other.txt", b"other")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.remove("notes.md");
    a.commit();
    b.save("notes.md", b"edited by B");
    b.commit();

    assert_eq!(
        fixture.contents(),
        [
            file("notes.md", b"edited by B"),
            file("other.txt", b"other")
        ]
    );
}

#[test]
fn a_delete_that_lands_after_an_edit_removes_the_file() {
    let fixture = drive_with(&[("notes.md", b"base"), ("other.txt", b"other")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.save("notes.md", b"edited by A");
    a.commit();
    b.remove("notes.md");
    b.commit();

    assert_eq!(fixture.contents(), [file("other.txt", b"other")]);
}

#[test]
fn a_rename_that_lands_after_an_edit_moves_the_file_as_the_renamer_had_it() {
    let fixture = drive_with(&[("draft.md", b"base")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.save("draft.md", b"edited by A");
    a.commit();
    b.rename("draft.md", "final.md");
    b.commit();

    assert_eq!(fixture.contents(), [file("final.md", b"base")]);
}

#[test]
fn an_edit_that_lands_after_a_rename_leaves_both_the_old_and_the_new_path() {
    let fixture = drive_with(&[("draft.md", b"base")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.rename("draft.md", "final.md");
    a.commit();
    b.save("draft.md", b"edited by B");
    b.commit();

    assert_eq!(
        fixture.contents(),
        [file("draft.md", b"edited by B"), file("final.md", b"base")]
    );
}

#[test]
fn new_folders_on_both_sides_merge_with_everything_in_them() {
    let fixture = drive_with(&[("readme.txt", b"hello")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.mkdir("shared");
    a.save("shared/a.txt", b"A's file");
    a.mkdir("only-a");
    a.commit();
    b.mkdir("shared");
    b.save("shared/b.txt", b"B's file");
    b.mkdir("only-b");
    b.commit();

    assert_eq!(
        fixture.contents(),
        [
            folder("only-a"),
            folder("only-b"),
            file("readme.txt", b"hello"),
            folder("shared"),
            file("shared/a.txt", b"A's file"),
            file("shared/b.txt", b"B's file"),
        ]
    );
}

#[test]
fn changes_inside_a_folder_merge_file_by_file() {
    let fixture = drive_with(&[("docs/a.txt", b"a"), ("docs/b.txt", b"b")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.save("docs/a.txt", b"a, edited by A");
    a.commit();
    b.save("docs/b.txt", b"b, edited by B");
    b.save("docs/c.txt", b"new from B");
    b.commit();

    assert_eq!(
        fixture.contents(),
        [
            folder("docs"),
            file("docs/a.txt", b"a, edited by A"),
            file("docs/b.txt", b"b, edited by B"),
            file("docs/c.txt", b"new from B"),
        ]
    );
}

#[test]
fn a_file_added_to_a_folder_that_the_other_writer_deleted_keeps_the_folder() {
    let fixture = drive_with(&[("docs/old.txt", b"old")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.remove("docs/old.txt");
    a.remove("docs");
    a.commit();
    b.save("docs/new.txt", b"added by B");
    b.commit();

    assert_eq!(
        fixture.contents(),
        [folder("docs"), file("docs/new.txt", b"added by B")]
    );
}

#[test]
fn a_folder_deleted_last_goes_unless_the_other_writer_added_to_it() {
    let fixture = drive_with(&[("docs/old.txt", b"old"), ("keep.txt", b"keep")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.save("docs/old.txt", b"edited by A");
    a.commit();
    b.remove("docs/old.txt");
    b.remove("docs");
    b.commit();

    assert_eq!(fixture.contents(), [file("keep.txt", b"keep")]);
}

#[test]
fn a_writer_that_merged_keeps_the_other_writers_changes_in_its_next_commits() {
    let fixture = Fixture::new();
    let a = fixture.mount();
    let b = fixture.mount();

    a.save("a.txt", b"A");
    a.commit();
    b.save("b.txt", b"B");
    b.commit();
    // B's view still shows the Head it mounted plus its own change; its next Commit must
    // not undo A's.
    b.save("b2.txt", b"B again");
    b.commit();
    a.save("a2.txt", b"A again");
    a.commit();

    assert_eq!(
        fixture.contents(),
        [
            file("a.txt", b"A"),
            file("a2.txt", b"A again"),
            file("b.txt", b"B"),
            file("b2.txt", b"B again"),
        ]
    );
}

#[test]
fn a_mount_keeps_showing_the_head_it_read_plus_its_own_commits_and_merges() {
    let fixture = Fixture::new();
    let a = fixture.mount();
    let b = fixture.mount();

    a.save("a.txt", b"A");
    a.commit();
    b.save("b.txt", b"B");
    b.commit();

    assert!(b.view.lookup(ROOT, "a.txt").is_err());
    assert!(b.view.lookup(ROOT, "b.txt").is_ok());
    assert_eq!(b.view.head(), fixture.coordinator.head());
}

#[test]
fn many_writers_at_once_all_land() {
    let fixture = Fixture::new();
    let writers: Vec<Writer> = (0..4).map(|_| fixture.mount()).collect();

    for (i, writer) in writers.iter().enumerate() {
        writer.save(&format!("file-{i}.txt"), format!("writer {i}").as_bytes());
    }
    for writer in writers {
        writer.unmount();
    }

    let expected: Vec<_> = (0..4)
        .map(|i| file(&format!("file-{i}.txt"), format!("writer {i}").as_bytes()))
        .collect();
    assert_eq!(fixture.contents(), expected);
}

#[test]
fn a_seed_lands_on_a_drive_another_writer_moved_by_merging() {
    let fixture = drive_with(&[("old.txt", b"old")]);
    let base = fixture.coordinator.head();
    let writer = fixture.mount();
    writer.save("theirs.txt", b"saved while the seed ran");
    writer.unmount();

    let mut dir = SourceDir::new();
    dir.insert_file("seeded.txt", b"from the seed".to_vec());
    let seeded = seed(fixture.store.as_ref(), &fixture.drive, &dir, base).unwrap();
    let head = land(
        fixture.store.as_ref(),
        &fixture.drive,
        fixture.coordinator.as_ref(),
        base,
        seeded,
    )
    .unwrap();

    assert_eq!(Some(head), fixture.coordinator.head());
    assert_eq!(
        fixture.contents(),
        [
            file("seeded.txt", b"from the seed"),
            file("theirs.txt", b"saved while the seed ran"),
        ]
    );
}

#[test]
fn a_seed_keeps_another_writers_edit_to_a_file_the_seed_left_as_it_was() {
    let fixture = drive_with(&[("kept.txt", b"as it was"), ("docs/a.txt", b"a")]);
    let base = fixture.coordinator.head();
    let writer = fixture.mount();
    writer.save("kept.txt", b"edited while the seed ran");
    writer.save("docs/a.txt", b"a, edited too");
    writer.unmount();

    let mut docs = SourceDir::new();
    docs.insert_file("a.txt", b"a".to_vec());
    let mut dir = SourceDir::new();
    dir.insert_file("kept.txt", b"as it was".to_vec());
    dir.insert_dir("docs", docs);
    dir.insert_file("new.txt", b"from the seed".to_vec());
    let seeded = seed(fixture.store.as_ref(), &fixture.drive, &dir, base).unwrap();
    land(
        fixture.store.as_ref(),
        &fixture.drive,
        fixture.coordinator.as_ref(),
        base,
        seeded,
    )
    .unwrap();

    assert_eq!(
        fixture.contents(),
        [
            folder("docs"),
            file("docs/a.txt", b"a, edited too"),
            file("kept.txt", b"edited while the seed ran"),
            file("new.txt", b"from the seed"),
        ]
    );
}

#[test]
fn an_edit_inside_a_folder_the_other_writer_replaced_with_a_file_keeps_only_what_was_edited() {
    let fixture = drive_with(&[("d/a.txt", b"a"), ("d/b.txt", b"b")]);
    let a = fixture.mount();
    let b = fixture.mount();

    a.remove("d/a.txt");
    a.remove("d/b.txt");
    a.remove("d");
    a.save("d", b"now a file");
    a.commit();
    b.save("d/a.txt", b"a, edited by B");
    b.commit();

    assert_eq!(
        fixture.contents(),
        [folder("d"), file("d/a.txt", b"a, edited by B")]
    );
}
