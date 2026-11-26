//! Tests for Drive Key Generations in the Commit pipeline (issue #86, SPEC §5.1, §5.6,
//! ADR-0017). A writer mounts the Drive through its view and Committer, against an in-RAM
//! fake 0G and a fake Coordinator that, like the Drive's Durable Object, refuses a Head
//! move sealed with an older generation than the Drive's. Removing an Agent is the
//! Coordinator moving the Drive to a new generation behind the writer's back.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use slashfs_core::crypto::{Cipher, DriveKeys};
use slashfs_core::manifest::{FileNode, FolderNode, Location};
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::{DriveView, NodeKind, ROOT, ReaderConfig};
use slashfs_core::{CommitConfig, Committer, Drive, Error, Head, HeadStore, Result, Storage};

/// The Drive's Durable Object: its Head, moved by compare-and-swap, and its keys at the
/// newest generation.
struct Coordinator {
    drive_id: [u8; 32],
    head: Mutex<Option<Head>>,
    keys: Mutex<DriveKeys>,
    /// How many Head moves it refused as sealed with an older generation.
    refused: Mutex<usize>,
}

impl Coordinator {
    fn new(drive: &Drive) -> Self {
        Self {
            drive_id: drive.id,
            head: Mutex::new(None),
            keys: Mutex::new(drive.keys.clone()),
            refused: Mutex::new(0),
        }
    }

    fn head(&self) -> Option<Head> {
        *self.head.lock().unwrap()
    }

    /// An Agent is removed and a Member's app makes the next generation. Returns the keys
    /// the removed Agent had.
    fn remove_an_agent(&self) -> DriveKeys {
        let mut keys = self.keys.lock().unwrap();
        let (next, _previous_key) = keys.next(&self.drive_id).unwrap();
        std::mem::replace(&mut *keys, next)
    }

    fn generation(&self) -> u32 {
        self.keys.lock().unwrap().generation()
    }
}

impl HeadStore for Coordinator {
    fn move_head(
        &self,
        _drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()> {
        if generation != self.generation() {
            *self.refused.lock().unwrap() += 1;
            return Err(Error::OldGeneration);
        }
        let mut current = self.head.lock().unwrap();
        if *current != expected {
            return Err(Error::HeadMoved { current: *current });
        }
        *current = Some(head);
        Ok(())
    }

    fn newest_keys(&self, _drive_id: &[u8; 32]) -> Result<DriveKeys> {
        Ok(self.keys.lock().unwrap().clone())
    }
}

struct Writer {
    view: Arc<DriveView<FakeStorage>>,
    committer: Committer<FakeStorage>,
}

struct Fixture {
    store: Arc<FakeStorage>,
    coordinator: Arc<Coordinator>,
    drive: Drive,
}

impl Fixture {
    fn new() -> Self {
        let drive = Drive::generate();
        Self {
            store: Arc::new(FakeStorage::new()),
            coordinator: Arc::new(Coordinator::new(&drive)),
            drive,
        }
    }

    /// Mounts the Drive with `keys`, as of the Head the Coordinator has now.
    fn mount_with(&self, keys: DriveKeys) -> Writer {
        let drive = Drive {
            id: self.drive.id,
            keys,
        };
        let view = Arc::new(DriveView::new(
            Arc::clone(&self.store),
            &drive,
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

    /// Mounts the Drive with the keys the Coordinator hands out now.
    fn mount(&self) -> Writer {
        self.mount_with(self.coordinator.keys.lock().unwrap().clone())
    }

    /// The sealed bytes at `at`.
    fn sealed(&self, at: Location) -> Vec<u8> {
        self.store
            .read_range(at.tx_seq, at.offset, at.length)
            .unwrap()
    }

    /// Where the root folder, the node of file `name` in it and that file's Chunks live,
    /// read with `cipher`.
    fn locations(&self, cipher: &Cipher, name: &str) -> (Location, Location, Vec<Location>) {
        let root = self.coordinator.head().unwrap().root;
        let folder =
            FolderNode::decode(&cipher.open_manifest(&self.sealed(root)).unwrap()).unwrap();
        let file_at = folder
            .child(name)
            .unwrap()
            .node
            .resolve(root.tx_seq)
            .unwrap();
        let file = FileNode::decode(&cipher.open_manifest(&self.sealed(file_at)).unwrap()).unwrap();
        let chunks = file
            .chunks
            .iter()
            .map(|c| c.location.resolve(file_at.tx_seq).unwrap())
            .collect();
        (root, file_at, chunks)
    }
}

impl Writer {
    fn save(&self, name: &str, content: &[u8]) {
        let id = self.view.create_file(ROOT, name, false).unwrap().id;
        self.view.set_attr(id, Some(0), None).unwrap();
        self.view.write(id, 0, content).unwrap();
    }

    fn read(&self, name: &str) -> Vec<u8> {
        let id = self.view.lookup(ROOT, name).unwrap();
        self.view.read(id, 0, 8 << 20).unwrap().0
    }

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
}

/// Bytes that cut into several Chunks, the same each time for the same `seed`.
fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ (i >> 9) as u8)
        .collect()
}

#[test]
fn a_commit_sealed_with_the_old_generation_is_refused_sealed_again_and_lands() {
    let fixture = Fixture::new();
    let writer = fixture.mount();
    writer.save("before.txt", b"written before the removal");
    writer.commit();

    // The writer still has the old keys when it saves this.
    fixture.coordinator.remove_an_agent();
    writer.save("after.txt", b"written after the removal");
    writer.commit();

    assert_eq!(*fixture.coordinator.refused.lock().unwrap(), 1);
    assert_eq!(writer.view.generation(), 2);
    assert_eq!(writer.view.status().last_error, None);
    writer.unmount();
    let reader = fixture.mount();
    assert_eq!(reader.read("before.txt"), b"written before the removal");
    assert_eq!(reader.read("after.txt"), b"written after the removal");
    reader.unmount();
}

#[test]
fn what_is_committed_after_the_removal_does_not_open_with_the_removed_agents_key() {
    let fixture = Fixture::new();
    let writer = fixture.mount();
    writer.save("plan.md", &content(1, 300 * 1024));
    writer.commit();

    let removed = fixture.coordinator.remove_an_agent();
    writer.save("secret.md", &content(2, 600 * 1024));
    writer.unmount();

    let newest = fixture.coordinator.keys.lock().unwrap().cipher();
    let (root, file, chunks) = fixture.locations(&newest, "secret.md");
    let old = removed.cipher();
    for at in [root, file] {
        assert!(matches!(
            old.open_manifest(&fixture.sealed(at)),
            Err(Error::Decrypt)
        ));
    }
    assert!(!chunks.is_empty());
    for at in chunks {
        assert!(matches!(
            old.open_chunk(&fixture.sealed(at)),
            Err(Error::Decrypt)
        ));
    }
    // A mount with the removed key can't even list the Drive now.
    let outsider = fixture.mount_with(removed);
    assert!(outsider.view.list(ROOT).is_err());
}

#[test]
fn every_earlier_pack_opens_with_the_newest_key_and_its_chunks_are_not_uploaded_again() {
    let fixture = Fixture::new();
    let early = content(3, 700 * 1024);
    let writer = fixture.mount();
    writer.save("early.bin", &early);
    writer.unmount();

    fixture.coordinator.remove_an_agent();
    fixture.coordinator.remove_an_agent();
    // A Mac that mounts now gets generation 3, with the older two encrypted under it.
    let writer = fixture.mount();
    assert_eq!(writer.view.generation(), 3);
    assert_eq!(writer.read("early.bin"), early);
    writer.save("copy.bin", &early);
    writer.commit();

    let record = writer.view.status().last_commit.unwrap();
    assert_eq!(record.new_chunks, 0, "{record:?}");
    let entries = writer.view.list(ROOT).unwrap();
    assert!(entries.iter().all(|e| e.attr.kind == NodeKind::File));
    writer.unmount();
    let reader = fixture.mount();
    assert_eq!(reader.read("copy.bin"), early);
    assert_eq!(reader.read("early.bin"), early);
    reader.unmount();
}
