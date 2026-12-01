use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use slashfs_client::devices::DeviceId;
use slashfs_client::drives::{self, DriveDirectory, HeadDirectory, Listing, LiveConnection};
use slashfs_client::generations::SealedKeys;
use slashfs_client::keys::MasterKeys;
use slashfs_client::seed::{SeedProgress, file_count, read_folder, seed_drive};
use slashfs_client::testing::{FakeDirectory, MemorySecrets};
use slashfs_core::coordinator::{
    AccountRecord, AgentRecord, CreatedAgent, Invitation, NewAgent, NewDrive, NewGeneration,
};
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

#[test]
fn after_init_and_seed_the_drive_opens_by_name_alone() {
    let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
    drives::init(&directory, &keys, "Drive").unwrap();

    let head = seed_drive(
        &store,
        &directory,
        &keys,
        "Drive",
        &folder(&[("a.txt", b"hello")]),
        |_| {},
    )
    .unwrap();

    let opened = drives::open(&directory, &keys, "Drive").unwrap();
    assert_eq!(opened.head, Some(head));
    let read = slashfs_core::cat(&store, &opened.drive, head, "a.txt").unwrap();
    assert_eq!(read, b"hello");
}

#[test]
fn a_seed_reports_how_many_files_it_commits_then_that_it_verifies() {
    let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
    drives::init(&directory, &keys, "Drive").unwrap();
    let mut source = folder(&[("a.txt", b"one"), ("b.txt", b"two")]);
    source.insert_dir("docs", folder(&[("c.txt", b"three")]));
    let mut seen = Vec::new();

    seed_drive(&store, &directory, &keys, "Drive", &source, |p| {
        seen.push(p)
    })
    .unwrap();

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
    drives::init(&directory, &keys, "Drive").unwrap();
    let first = seed_drive(
        &store,
        &directory,
        &keys,
        "Drive",
        &folder(&[("a.txt", b"one")]),
        |_| {},
    )
    .unwrap();

    let second = seed_drive(
        &store,
        &directory,
        &keys,
        "Drive",
        &folder(&[("a.txt", b"two")]),
        |_| {},
    )
    .unwrap();

    assert_ne!(second, first);
    let opened = drives::open(&directory, &keys, "Drive").unwrap();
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

impl DriveDirectory for RacedDirectory<'_> {
    fn list(&self) -> Result<Listing> {
        self.inner.list()
    }

    fn set_account_key(&self, public_key: &[u8; 32]) -> Result<()> {
        self.inner.set_account_key(public_key)
    }

    fn account(&self) -> Result<AccountRecord> {
        self.inner.account()
    }

    fn record_device(&self, device: &DeviceId) -> Result<()> {
        self.inner.record_device(device)
    }

    fn mark_recovery_key_copied(&self) -> Result<()> {
        self.inner.mark_recovery_key_copied()
    }

    fn create_personal_workspace(&self, wrapped_key: &[u8]) -> Result<()> {
        self.inner.create_personal_workspace(wrapped_key)
    }

    fn create(&self, drive: &NewDrive) -> Result<()> {
        self.inner.create(drive)
    }

    fn agents(&self, workspace_id: &str) -> Result<Vec<AgentRecord>> {
        self.inner.agents(workspace_id)
    }

    fn create_agent(&self, workspace_id: &str, agent: &NewAgent) -> Result<CreatedAgent> {
        self.inner.create_agent(workspace_id, agent)
    }

    fn remove_agent(&self, workspace_id: &str, agent_id: &[u8; 16]) -> Result<()> {
        self.inner.remove_agent(workspace_id, agent_id)
    }

    fn create_shared_workspace(&self, name: &str) -> Result<String> {
        self.inner.create_shared_workspace(name)
    }

    fn set_up_shared_workspace(&self, workspace_id: &str, sealed_key: &[u8]) -> Result<()> {
        self.inner.set_up_shared_workspace(workspace_id, sealed_key)
    }

    fn invite(&self, workspace_id: &str, email: &str) -> Result<()> {
        self.inner.invite(workspace_id, email)
    }

    fn invitations(&self) -> Result<Vec<Invitation>> {
        self.inner.invitations()
    }

    fn decline_invitation(&self, workspace_id: &str) -> Result<()> {
        self.inner.decline_invitation(workspace_id)
    }

    fn seal_for_member(
        &self,
        workspace_id: &str,
        user_id: &str,
        generation: u32,
        sealed_key: &[u8],
    ) -> Result<()> {
        self.inner
            .seal_for_member(workspace_id, user_id, generation, sealed_key)
    }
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
            let other = drives::open(self.inner, self.keys, "Drive")?;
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
    drives::init(&directory, &keys, "Drive").unwrap();
    seed_drive(
        &store,
        &directory,
        &keys,
        "Drive",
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
        &keys,
        "Drive",
        &folder(&[("a.txt", b"two")]),
        |_| {},
    )
    .unwrap();

    let opened = drives::open(&directory, &keys, "Drive").unwrap();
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
