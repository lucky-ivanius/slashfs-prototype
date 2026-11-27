//! Removing a Member through `slashfs-client`'s public API (issue #88, SPEC §5.6, ADR-0017):
//! a Member removed in Clerk's dashboard has their mounts unmounted and refused, and a
//! remaining Member's mount makes a new Workspace Key and a new Drive Key, which the removed
//! Member's keys don't open. It runs against the in-memory Coordinator, which several
//! accounts sign in to, the fake mount adapter and an in-RAM 0G.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slashfs_client::drives::{self, DriveDirectory, HeadDirectory, NamedDrive};
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{
    self, MountEnv, MountEvent, MountHandle, MountOptions, MountState, Removed, Timings,
};
use slashfs_client::testing::{FakeDirectory, FakeMemoryPressure, FakeMounts, MemorySecrets};
use slashfs_client::workspaces::{self, Workspace};
use slashfs_core::coordinator::{CoordinatorError, WorkspaceRecord};
use slashfs_core::crypto::KeyBinding;
use slashfs_core::manifest::Location;
use slashfs_core::storage::TxSeq;
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::ReaderConfig;
use slashfs_core::{CommitConfig, Head};

/// Mount timings fast enough for tests. Commits start 20 ms after the last change.
fn quick() -> Timings {
    Timings {
        mount_poll: Duration::from_millis(5),
        unmount_patience: Duration::from_millis(50),
        unmount_retry: Duration::from_millis(5),
        drain_poll: Duration::from_millis(5),
        drain_note: Duration::from_secs(60),
        linger: Duration::from_millis(30),
        memory_poll: Duration::from_millis(50),
        commit: CommitConfig {
            idle: Duration::from_millis(20),
            retry: Duration::from_millis(10),
            max_retry: Duration::from_millis(10),
            ..CommitConfig::default()
        },
        live_poll: Duration::from_millis(5),
        live_retry: Duration::from_millis(5),
        live_max_retry: Duration::from_millis(20),
    }
}

/// One person's Mac: their account at the Coordinator, the Master Keys its Keychain keeps, and
/// a mount table with a folder to mount in.
struct Mac {
    directory: Arc<FakeDirectory>,
    keys: MasterKeys,
    env: Arc<MountEnv<Arc<FakeMounts>>>,
    mounts: Arc<FakeMounts>,
    home: tempfile::TempDir,
    _sockets: tempfile::TempDir,
}

/// A mount, and what it told the front end.
struct Mounted {
    handle: MountHandle,
    events: Arc<Mutex<Vec<MountEvent>>>,
}

impl Mac {
    /// A Mac signed in as `directory`'s account, set up with a first Drive called `first`.
    fn set_up(directory: FakeDirectory, first: &str) -> Self {
        let mounts = Arc::new(FakeMounts::default());
        let sockets = tempfile::tempdir().unwrap();
        let mac = Self {
            directory: Arc::new(directory),
            keys: Arc::new(MemorySecrets::default()).master_keys(),
            env: Arc::new(MountEnv {
                adapter: Arc::clone(&mounts),
                status_dir: sockets.path().join("slashfs"),
                memory: Arc::new(FakeMemoryPressure::default()),
                reader: ReaderConfig::default(),
                timings: quick(),
            }),
            mounts,
            home: tempfile::tempdir().unwrap(),
            _sockets: sockets,
        };
        drives::init(mac.directory.as_ref(), &mac.keys, first).unwrap();
        mac
    }

    fn mountpoint(&self, name: &str) -> PathBuf {
        self.home.path().join("slashfs").join(name)
    }

    /// The Drive called `name`, as this Mac opens it now.
    fn open(&self, name: &str) -> NamedDrive {
        drives::open(self.directory.as_ref(), &self.keys, name).unwrap()
    }

    /// Mounts the Drive called `name`, and waits until it is mounted.
    fn mount(&self, storage: &Arc<FakeStorage>, name: &str) -> Mounted {
        let events = Arc::new(Mutex::new(Vec::new()));
        let heard = Arc::clone(&events);
        let handle = mount::start(
            &self.env,
            Arc::clone(storage),
            Arc::clone(&self.directory) as Arc<dyn DriveDirectory> as _,
            self.open(name),
            MountOptions::new(self.mountpoint(name)),
            move |event| heard.lock().unwrap().push(event),
        )
        .unwrap();
        eventually("the Drive mounts", || {
            handle.status().state == MountState::Mounted
        });
        Mounted { handle, events }
    }

    fn save(&self, drive: &str, name: &str, content: &[u8]) {
        self.mounts
            .save(&self.mountpoint(drive), name, content)
            .unwrap();
    }

    /// The Workspace `id` as the Coordinator lists it to this Mac's account.
    fn workspace(&self, id: &str) -> Option<WorkspaceRecord> {
        self.directory
            .workspaces()
            .into_iter()
            .find(|w| w.workspace_id == id)
    }
}

/// Alice, who makes the shared Workspace "Acme" with a Drive "Plans", and Bob and Carol, whom
/// she adds to it, on one Coordinator and one 0G.
struct Team {
    storage: Arc<FakeStorage>,
    alice: Mac,
    bob: Mac,
    carol: Mac,
    acme: Workspace,
}

impl Team {
    fn new() -> Self {
        let alice = Mac::set_up(FakeDirectory::for_user("user_alice"), "Alice's");
        let bob = Mac::set_up(
            alice
                .directory
                .another_account("user_bob", "bob@example.com"),
            "Bob's",
        );
        let carol = Mac::set_up(
            alice
                .directory
                .another_account("user_carol", "carol@example.com"),
            "Carol's",
        );
        let acme = workspaces::create(alice.directory.as_ref(), &alice.keys, "Acme").unwrap();
        drives::create(alice.directory.as_ref(), &alice.keys, &acme.id, "Plans").unwrap();
        for (mac, email) in [(&bob, "bob@example.com"), (&carol, "carol@example.com")] {
            workspaces::invite(alice.directory.as_ref(), &alice.keys, &acme.id, email).unwrap();
            workspaces::accept(mac.directory.as_ref(), &acme.id).unwrap();
        }
        // Alice's app lists the Drives, which seals the Workspace Key to both.
        drives::list(alice.directory.as_ref(), &alice.keys).unwrap();
        Self {
            storage: Arc::new(FakeStorage::new()),
            alice,
            bob,
            carol,
            acme,
        }
    }

    /// Takes Bob out of "Acme" in Clerk's dashboard, whose webhook reaches the Coordinator.
    fn remove_bob(&self) {
        self.alice
            .directory
            .remove_in_clerk(&self.acme.id, "user_bob");
    }

    fn plans(&self) -> [u8; 32] {
        self.alice.open("Plans").drive.id
    }

    /// Drive `id` as the Coordinator keeps it: its Drive Key Generation, the generation of
    /// the Workspace Key it is wrapped under, and whether it needs a new one.
    fn generations_of(&self, id: &[u8; 32]) -> (u32, u32, bool) {
        let drive = self
            .alice
            .directory
            .drives()
            .into_iter()
            .find(|d| d.drive_id == *id)
            .unwrap();
        (
            drive.generation,
            drive.workspace_generation,
            drive.needs_generation,
        )
    }

    fn head(&self) -> Option<Head> {
        self.alice.directory.head(&self.plans()).unwrap()
    }

    /// "Plans" as the Coordinator keeps it: its Drive Key Generation, the generation of the
    /// Workspace Key it is wrapped under, and whether it needs a new one.
    fn generations(&self) -> (u32, u32, bool) {
        let drive = self
            .alice
            .directory
            .drives()
            .into_iter()
            .find(|d| d.drive_id == self.plans())
            .unwrap();
        (
            drive.generation,
            drive.workspace_generation,
            drive.needs_generation,
        )
    }

    /// `name` in "Plans" at its Head now, read with `drive`'s keys.
    fn read_with(&self, drive: &NamedDrive, name: &str) -> slashfs_core::Result<Vec<u8>> {
        let head = self.head().expect("the Drive has a Head");
        slashfs_core::cat(self.storage.as_ref(), &drive.drive, head, name)
    }

    /// Waits until `name` in "Plans" reads as `content` with the newest keys.
    fn wait_for(&self, name: &str, content: &[u8]) {
        eventually(&format!("{name} lands"), || {
            self.head().is_some()
                && self
                    .read_with(&self.alice.open("Plans"), name)
                    .is_ok_and(|b| b == content)
        });
    }
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let give_up = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < give_up, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A Head nothing is at, for a Head move that must be refused before it is looked at.
fn some_head() -> Head {
    Head {
        root: Location {
            tx_seq: TxSeq(1),
            offset: 0,
            length: 120,
        },
    }
}

fn unmount(mounted: Mounted) {
    mounted.handle.control().unmount(false).unwrap();
    mounted.handle.wait().unwrap();
}

#[test]
fn a_member_removed_in_clerk_has_their_mount_unmounted_says_why_and_is_refused() {
    let team = Team::new();
    let bobs = team.bob.mount(&team.storage, "Plans");
    let plans = team.plans();

    team.remove_bob();

    eventually("Bob's Drive is unmounted", || {
        !team.bob.mounts.is_mounted(&team.bob.mountpoint("Plans"))
    });
    assert!(bobs.handle.status().removed);
    let events = Arc::clone(&bobs.events);
    let err = bobs.handle.wait().unwrap_err();
    assert!(err.downcast_ref::<Removed>().is_some(), "{err:#}");
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, MountEvent::Removed { .. })),
        "the front end hears why the Drive went"
    );
    // The Coordinator refuses him a Head, the keys and a Commit.
    for refused in [
        team.bob.directory.head(&plans).map(|_| ()),
        team.bob.directory.sealed_keys(&plans).map(|_| ()),
        team.bob.directory.move_head(&plans, None, some_head(), 1),
    ] {
        let err = refused.unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<CoordinatorError>(),
                Some(CoordinatorError::DriveNotFound(_))
            ),
            "{err:#}"
        );
    }
    assert!(team.bob.workspace(&team.acme.id).is_none());
}

#[test]
fn a_remaining_members_mount_makes_a_new_workspace_key_and_drive_key_the_removed_member_cant_open()
{
    let team = Team::new();
    let alices = team.alice.mount(&team.storage, "Plans");
    team.alice
        .save("Plans", "before.txt", b"before the removal");
    team.wait_for("before.txt", b"before the removal");
    let kept_by_bob = team.bob.open("Plans");
    let bobs_workspace_key = team.bob.workspace(&team.acme.id).unwrap();

    team.remove_bob();
    eventually("Alice's mount makes generation 2 of both keys", || {
        team.generations() == (2, 2, false)
    });
    team.alice.save("Plans", "after.txt", b"after the removal");
    team.wait_for("after.txt", b"after the removal");

    let workspace = team.alice.workspace(&team.acme.id).unwrap();
    assert_eq!(
        (workspace.generation, workspace.needs_generation),
        (2, false)
    );
    assert_eq!(workspace.previous_keys.len(), 1);
    // The keys Bob kept open nothing Committed since, nor the new Drive Key.
    assert!(team.read_with(&kept_by_bob, "after.txt").is_err());
    let bobs_old_key = team
        .bob
        .keys
        .load("user_bob")
        .unwrap()
        .unwrap()
        .open_workspace_key(
            &team.acme.id,
            bobs_workspace_key.generation,
            bobs_workspace_key.key.as_deref().unwrap(),
        )
        .unwrap();
    let newest = team
        .alice
        .directory
        .drives()
        .into_iter()
        .find(|d| d.drive_id == team.plans())
        .unwrap();
    let binding = KeyBinding {
        workspace_id: &team.acme.id,
        generation: newest.generation,
    };
    assert!(
        bobs_old_key
            .unwrap_drive_key(&binding, &newest.drive_id, &newest.wrapped_key)
            .is_err()
    );
    // Carol, who stayed, opens the new keys, and with them what came before.
    let carols = team.carol.open("Plans");
    assert_eq!(carols.generation, 2);
    assert_eq!(
        team.read_with(&carols, "after.txt").unwrap(),
        b"after the removal"
    );
    assert_eq!(
        team.read_with(&carols, "before.txt").unwrap(),
        b"before the removal"
    );
    unmount(alices);
}

#[test]
fn a_member_removed_while_nothing_was_mounted_is_caught_up_when_a_mac_mounts() {
    let team = Team::new();
    team.remove_bob();
    assert_eq!(team.generations(), (1, 1, true));

    let carols = team.carol.mount(&team.storage, "Plans");

    eventually("Carol's mount makes generation 2 of both keys", || {
        team.generations() == (2, 2, false)
    });
    unmount(carols);
}

#[test]
fn two_macs_that_make_the_new_workspace_key_at_once_leave_exactly_one() {
    let team = Team::new();
    let alices = team.alice.mount(&team.storage, "Plans");
    let carols = team.carol.mount(&team.storage, "Plans");

    team.remove_bob();
    eventually("a Mac makes generation 2 of both keys", || {
        team.generations() == (2, 2, false)
    });
    team.alice.save("Plans", "alice.txt", b"from Alice");
    team.carol.save("Plans", "carol.txt", b"from Carol");

    team.wait_for("alice.txt", b"from Alice");
    team.wait_for("carol.txt", b"from Carol");
    let workspace = team.alice.workspace(&team.acme.id).unwrap();
    assert_eq!(workspace.generation, 2);
    assert_eq!(workspace.previous_keys.len(), 1);
    for mounted in [alices, carols] {
        unmount(mounted);
    }
}

#[test]
fn a_drive_made_after_a_removal_is_wrapped_under_the_new_workspace_key() {
    let team = Team::new();
    team.remove_bob();
    let carols = team.carol.mount(&team.storage, "Plans");
    eventually("Carol's mount makes generation 2 of both keys", || {
        team.generations() == (2, 2, false)
    });

    let made = drives::create(
        team.alice.directory.as_ref(),
        &team.alice.keys,
        &team.acme.id,
        "Later",
    )
    .unwrap();

    let record = team
        .alice
        .directory
        .drives()
        .into_iter()
        .find(|d| d.drive_id == made.drive.id)
        .unwrap();
    assert_eq!(
        (
            record.generation,
            record.workspace_generation,
            record.needs_generation
        ),
        (1, 2, false)
    );
    assert_eq!(team.carol.open("Later").drive.id, made.drive.id);
    unmount(carols);
}

#[test]
fn the_mac_that_makes_the_new_workspace_key_also_makes_the_new_keys_of_drives_nobody_mounts() {
    let team = Team::new();
    let logs = drives::create(
        team.alice.directory.as_ref(),
        &team.alice.keys,
        &team.acme.id,
        "Logs",
    )
    .unwrap();
    let alices = team.alice.mount(&team.storage, "Plans");

    team.remove_bob();

    eventually(
        "the Drive nobody mounts gets generation 2 of both keys",
        || team.generations_of(&logs.drive.id) == (2, 2, false),
    );
    assert_eq!(team.generations(), (2, 2, false));
    assert_eq!(team.carol.open("Logs").generation, 2);
    unmount(alices);
}
