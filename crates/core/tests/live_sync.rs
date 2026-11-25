//! Live Sync in the engine (issue #80, SPEC §5.6): a mounted view hears each Head another
//! writer moved the Drive to, and switches to it for every path it has nothing Pending for,
//! with no remount. Each writer mounts the Drive through its own view and Committer, against
//! one in-RAM fake 0G and a fake Coordinator that moves the Head by compare-and-swap.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::{DriveView, Heard, NodeId, ROOT, ReaderConfig};
use slashfs_core::{CommitConfig, Committer, Drive, Error, Head, HeadStore, Result};

/// The Drive's Durable Object: its Head, moved by compare-and-swap.
#[derive(Default)]
struct Coordinator {
    head: Mutex<Option<Head>>,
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

/// A Drive, its 0G and its Coordinator.
struct Fixture {
    store: Arc<FakeStorage>,
    coordinator: Arc<Coordinator>,
    drive: Drive,
}

/// One writer with the Drive mounted.
struct Writer {
    view: Arc<DriveView<FakeStorage>>,
    committer: Committer<FakeStorage>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            store: Arc::new(FakeStorage::new()),
            coordinator: Arc::default(),
            drive: Drive::generate(),
        }
    }

    /// Mounts the Drive as of the Head the Coordinator has now, as a mount does. Its
    /// changes Commit `idle` after the last one.
    fn mount_with(&self, idle: Duration) -> Writer {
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
                idle,
                retry: Duration::from_millis(20),
                ..CommitConfig::default()
            },
        )
        .unwrap();
        Writer { view, committer }
    }

    fn mount(&self) -> Writer {
        self.mount_with(Duration::from_millis(20))
    }

    /// A Drive that already holds `files`, Committed from one writer that has unmounted.
    fn with(files: &[(&str, &[u8])]) -> Self {
        let fixture = Self::new();
        let writer = fixture.mount();
        for (path, content) in files {
            let mut dir = ROOT;
            if let Some((folders, _)) = path.rsplit_once('/') {
                for name in folders.split('/') {
                    dir = match writer.view.lookup(dir, name) {
                        Ok(id) => id,
                        Err(_) => writer.view.mkdir(dir, name).unwrap().id,
                    };
                }
            }
            writer.save(path, content);
        }
        writer.unmount();
        fixture
    }

    /// The Head as Live Sync pushes it after a move.
    fn moved(&self) -> Heard {
        Heard::Moved(self.coordinator.head().expect("the Drive has a Head"))
    }

    /// The Head as Live Sync tells it on connecting, or when asked.
    fn current(&self) -> Heard {
        Heard::Current(self.coordinator.head())
    }
}

impl Writer {
    /// The node at slash-separated `path`.
    fn node(&self, path: &str) -> NodeId {
        path.split('/')
            .fold(ROOT, |dir, name| self.view.lookup(dir, name).unwrap())
    }

    fn parent_and_name<'a>(&self, path: &'a str) -> (NodeId, &'a str) {
        match path.rsplit_once('/') {
            Some((dir, name)) => (self.node(dir), name),
            None => (ROOT, path),
        }
    }

    /// Saves `content` as the whole of file `path`, making it if needed.
    fn save(&self, path: &str, content: &[u8]) {
        let (dir, name) = self.parent_and_name(path);
        let id = self.view.create_file(dir, name, false).unwrap().id;
        self.view.set_attr(id, Some(0), None).unwrap();
        self.view.write(id, 0, content).unwrap();
    }

    fn remove(&self, path: &str) {
        let (dir, name) = self.parent_and_name(path);
        self.view.remove(dir, name).unwrap();
    }

    /// The whole of file `path`, or `None` if there is no such file.
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let mut dir = ROOT;
        let mut names = path.split('/').peekable();
        while let Some(name) = names.next() {
            let id = self.view.lookup(dir, name).ok()?;
            if names.peek().is_none() {
                return Some(self.view.read(id, 0, 1 << 20).unwrap().0);
            }
            dir = id;
        }
        None
    }

    /// The names in folder `path` ("" for the top), in order.
    fn names(&self, path: &str) -> Vec<String> {
        let dir = if path.is_empty() {
            ROOT
        } else {
            self.node(path)
        };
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

    /// Waits until everything saved here is Committed.
    fn commit(&self) {
        assert!(
            self.view.wait_until_committed(Duration::from_secs(10)),
            "{:?}",
            self.view.status()
        );
    }

    /// Commits everything saved here, as an unmount does, and stops.
    fn unmount(self) {
        self.committer.drain();
        self.commit();
        self.committer.stop();
    }
}

#[test]
fn a_file_another_writer_committed_shows_once_its_head_is_heard() {
    let fixture = Fixture::new();
    let (a, b) = (fixture.mount(), fixture.mount());
    assert!(b.names("").is_empty());

    a.save("notes.md", b"from a");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert_eq!(b.names(""), ["notes.md"]);
    assert_eq!(b.read("notes.md").as_deref(), Some(&b"from a"[..]));
    assert_eq!(b.view.head(), fixture.coordinator.head());
    a.unmount();
    b.unmount();
}

#[test]
fn a_changed_file_shows_its_new_content_and_keeps_its_node_and_a_removed_one_goes() {
    let fixture = Fixture::with(&[("notes.md", b"old"), ("old.txt", b"bye")]);
    let (a, b) = (fixture.mount(), fixture.mount());
    let notes = b.node("notes.md");
    assert_eq!(b.read("notes.md").as_deref(), Some(&b"old"[..]));
    let before = b.view.getattr(notes).unwrap().mtime;

    a.save("notes.md", b"new and longer");
    a.remove("old.txt");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert_eq!(b.names(""), ["notes.md"]);
    assert_eq!(b.node("notes.md"), notes, "the same node number");
    assert_eq!(b.read("notes.md").as_deref(), Some(&b"new and longer"[..]));
    let attr = b.view.getattr(notes).unwrap();
    assert_eq!(attr.size, 14);
    assert!(attr.mtime > before, "a mount client sees it changed");
    a.unmount();
    b.unmount();
}

#[test]
fn a_file_with_pending_changes_keeps_them_and_they_merge_when_it_commits() {
    let fixture = Fixture::with(&[("notes.md", b"base"), ("todo.txt", b"base")]);
    let a = fixture.mount();
    let b = fixture.mount_with(Duration::from_secs(3600));
    b.save("notes.md", b"b's notes");

    a.save("notes.md", b"a's notes");
    a.save("todo.txt", b"a's todo");
    a.save("new.txt", b"a's new file");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert_eq!(b.read("notes.md").as_deref(), Some(&b"b's notes"[..]));
    assert_eq!(b.read("todo.txt").as_deref(), Some(&b"a's todo"[..]));
    assert_eq!(b.read("new.txt").as_deref(), Some(&b"a's new file"[..]));
    assert!(b.view.status().pending, "b's save is still Pending");

    a.unmount();
    b.unmount();
    let c = fixture.mount();
    assert_eq!(c.names(""), ["new.txt", "notes.md", "todo.txt"]);
    assert_eq!(c.read("notes.md").as_deref(), Some(&b"b's notes"[..]));
    assert_eq!(c.read("todo.txt").as_deref(), Some(&b"a's todo"[..]));
    c.unmount();
}

#[test]
fn inside_a_folder_with_pending_changes_the_other_paths_still_follow() {
    let fixture = Fixture::with(&[
        ("docs/keep.md", b"base"),
        ("docs/gone.md", b"base"),
        ("docs/edit.md", b"base"),
        ("other/x.txt", b"base"),
    ]);
    let a = fixture.mount();
    let b = fixture.mount_with(Duration::from_secs(3600));
    assert_eq!(b.names("other"), ["x.txt"]);
    b.remove("docs/gone.md");
    b.save("docs/mine.md", b"b's");

    a.save("docs/gone.md", b"a edited what b removed");
    a.save("docs/edit.md", b"a's edit");
    a.save("docs/theirs.md", b"a's");
    a.remove("docs/keep.md");
    a.save("other/x.txt", b"a's x");
    a.save("other/y.txt", b"a's y");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert_eq!(b.names("docs"), ["edit.md", "mine.md", "theirs.md"]);
    assert_eq!(b.read("docs/edit.md").as_deref(), Some(&b"a's edit"[..]));
    assert_eq!(b.names("other"), ["x.txt", "y.txt"]);
    assert_eq!(b.read("other/x.txt").as_deref(), Some(&b"a's x"[..]));

    a.unmount();
    b.unmount();
    let c = fixture.mount();
    assert_eq!(c.names("docs"), ["edit.md", "mine.md", "theirs.md"]);
    assert_eq!(c.names("other"), ["x.txt", "y.txt"]);
    c.unmount();
}

#[test]
fn a_folder_with_a_pending_delete_comes_back_with_only_what_another_writer_added_to_it() {
    let fixture = Fixture::with(&[("old/a.txt", b"base"), ("old/sub/b.txt", b"base")]);
    let a = fixture.mount();
    let b = fixture.mount_with(Duration::from_secs(3600));
    b.remove("old/sub/b.txt");
    b.remove("old/sub");
    b.remove("old/a.txt");
    b.remove("old");

    a.save("old/sub/new.txt", b"a's");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert_eq!(b.names(""), ["old"]);
    assert_eq!(b.names("old"), ["sub"]);
    assert_eq!(b.names("old/sub"), ["new.txt"]);
    a.unmount();
    b.unmount();
    let c = fixture.mount();
    assert_eq!(c.names("old/sub"), ["new.txt"]);
    assert_eq!(c.names("old"), ["sub"]);
    c.unmount();
}

#[test]
fn a_folder_with_a_pending_delete_stays_gone_when_the_other_writer_only_edited_in_it() {
    let fixture = Fixture::with(&[("old/a.txt", b"base")]);
    let a = fixture.mount();
    let b = fixture.mount_with(Duration::from_secs(3600));
    b.remove("old/a.txt");
    b.remove("old");

    a.save("old/a.txt", b"a's edit");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert!(b.names("").is_empty());
    a.unmount();
    b.unmount();
    assert!(fixture.mount().names("").is_empty());
}

#[test]
fn a_folder_both_writers_made_shows_what_both_put_in_it_and_keeps_it_after_committing() {
    let fixture = Fixture::new();
    let a = fixture.mount();
    let b = fixture.mount_with(Duration::from_secs(3600));
    b.view.mkdir(ROOT, "x").unwrap();
    b.save("x/b.txt", b"b's");

    a.view.mkdir(ROOT, "x").unwrap();
    a.save("x/a.txt", b"a's");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert_eq!(b.names("x"), ["a.txt", "b.txt"]);
    a.unmount();
    b.unmount();
    let c = fixture.mount();
    assert_eq!(c.names("x"), ["a.txt", "b.txt"]);
    c.unmount();
}

#[test]
fn a_folder_renamed_over_another_takes_in_what_the_other_writer_added_there() {
    let fixture = Fixture::new();
    let setup = fixture.mount();
    setup.view.mkdir(ROOT, "doc").unwrap();
    setup.unmount();
    let a = fixture.mount();
    let b = fixture.mount_with(Duration::from_secs(3600));
    b.view.mkdir(ROOT, "tmp").unwrap();
    b.save("tmp/mine.txt", b"b's");
    b.view.rename(ROOT, "tmp", ROOT, "doc").unwrap();

    a.save("doc/theirs.txt", b"a's");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert_eq!(b.names("doc"), ["mine.txt", "theirs.txt"]);
    a.unmount();
    b.unmount();
    let c = fixture.mount();
    assert_eq!(c.names("doc"), ["mine.txt", "theirs.txt"]);
    c.unmount();
}

#[test]
fn a_rename_with_pending_changes_keeps_the_new_name_only() {
    let fixture = Fixture::with(&[("draft.md", b"base")]);
    let a = fixture.mount();
    let b = fixture.mount_with(Duration::from_secs(3600));
    b.view.rename(ROOT, "draft.md", ROOT, "final.md").unwrap();

    a.save("draft.md", b"a's edit");
    a.commit();
    b.view.follow(fixture.moved()).unwrap();

    assert_eq!(b.names(""), ["final.md"]);
    assert_eq!(b.read("final.md").as_deref(), Some(&b"base"[..]));
    a.unmount();
    b.unmount();
}

#[test]
fn after_its_own_commit_a_mount_ignores_moves_until_it_hears_the_head_now() {
    let fixture = Fixture::new();
    let (a, b) = (fixture.mount(), fixture.mount());
    assert!(!b.view.take_head_request());
    a.save("a.txt", b"A");
    a.commit();
    let stale = fixture.moved();
    b.save("b.txt", b"B");
    b.commit();

    // a's move reaches b only after b's merged Commit landed on top of it.
    b.view.follow(stale).unwrap();
    assert_eq!(
        b.names(""),
        ["b.txt"],
        "an older Head doesn't undo b's Commit"
    );
    assert!(b.view.take_head_request(), "b asks for the Head now");
    assert!(!b.view.take_head_request(), "once");

    b.view.follow(fixture.current()).unwrap();
    assert_eq!(b.names(""), ["a.txt", "b.txt"]);
    assert_eq!(b.view.head(), fixture.coordinator.head());
    a.unmount();
    b.unmount();
}

#[test]
fn an_answer_asked_for_before_the_mounts_latest_commit_is_not_taken_as_the_head_now() {
    let fixture = Fixture::new();
    let b = fixture.mount();
    b.save("one.txt", b"1");
    b.commit();
    assert!(b.view.take_head_request());
    let first_answer = fixture.current();
    b.save("two.txt", b"2");
    b.commit();

    // The answer to the ask made before the second Commit only arrives now.
    b.view.follow(first_answer).unwrap();
    assert_eq!(b.names(""), ["one.txt", "two.txt"]);
    assert!(b.view.take_head_request(), "b asks again");

    b.view.follow(fixture.current()).unwrap();
    assert_eq!(b.view.head(), fixture.coordinator.head());
    assert_eq!(b.names(""), ["one.txt", "two.txt"]);
    b.unmount();
}

#[test]
fn every_head_heard_in_turn_is_followed() {
    let fixture = Fixture::with(&[("n.txt", b"0")]);
    let (a, b) = (fixture.mount(), fixture.mount());
    for n in 1..=3 {
        let content = n.to_string();
        a.save("n.txt", content.as_bytes());
        a.commit();
        b.view.follow(fixture.moved()).unwrap();
        assert_eq!(b.read("n.txt"), Some(content.into_bytes()));
    }
    a.unmount();
    b.unmount();
}
