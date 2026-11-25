//! Drive Key Generations through `slashfs-client`'s public API (issue #86, SPEC §5.6,
//! ADR-0017): removing an Agent makes a Member's mount start a new generation, every mount
//! takes it, and nothing Committed afterwards opens with the removed Agent's key. It runs
//! against the in-memory Coordinator, the fake mount adapter and an in-RAM 0G.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slashfs_client::agents::{self, AgentDirectory, AgentToken};
use slashfs_client::drives::{self, DriveDirectory, HeadDirectory, NamedDrive};
use slashfs_client::generations;
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{self, MountEnv, MountHandle, MountOptions, MountState, Timings};
use slashfs_client::testing::{FakeDirectory, FakeMemoryPressure, FakeMounts, MemorySecrets};
use slashfs_core::coordinator::DriveAccess;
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

/// One machine, a Mac or a sandbox: its mount table, its status sockets and a folder to
/// mount in.
struct Machine {
    env: Arc<MountEnv<Arc<FakeMounts>>>,
    mounts: Arc<FakeMounts>,
    home: tempfile::TempDir,
    _sockets: tempfile::TempDir,
}

impl Machine {
    fn new() -> Self {
        let mounts = Arc::new(FakeMounts::default());
        let sockets = tempfile::tempdir().unwrap();
        Self {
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
        }
    }

    fn mountpoint(&self, name: &str) -> PathBuf {
        self.home.path().join("slashfs").join(name)
    }

    /// Mounts `drive` through `directory`, a person's or an Agent's.
    fn mount(
        &self,
        storage: &Arc<FakeStorage>,
        directory: Arc<dyn HeadDirectory>,
        drive: NamedDrive,
    ) -> MountHandle {
        let mountpoint = self.mountpoint(&drive.name);
        let handle = mount::start(
            &self.env,
            Arc::clone(storage),
            directory,
            drive,
            MountOptions::new(&mountpoint),
            |_| {},
        )
        .unwrap();
        eventually("the Drive mounts", || {
            handle.status().state == MountState::Mounted
        });
        handle
    }

    fn save(&self, drive: &str, name: &str, content: &[u8]) {
        self.mounts
            .save(&self.mountpoint(drive), name, content)
            .unwrap();
    }
}

/// An Admin's account with Drive "Notes", on one Coordinator and one 0G.
struct World {
    storage: Arc<FakeStorage>,
    directory: Arc<FakeDirectory>,
    keys: MasterKeys,
    notes: NamedDrive,
}

/// An Agent of "Notes", and the Coordinator as its sandbox reaches it.
struct Sandbox {
    id: [u8; 16],
    token: AgentToken,
    directory: Arc<dyn AgentDirectory>,
}

impl World {
    fn new() -> Self {
        let directory = Arc::new(FakeDirectory::default());
        let keys = Arc::new(MemorySecrets::default()).master_keys();
        let notes = drives::init(directory.as_ref(), &keys, "Notes").unwrap();
        Self {
            storage: Arc::new(FakeStorage::new()),
            directory,
            keys,
            notes,
        }
    }

    /// Makes a read-write Agent of "Notes", as "New Agent…" in the app does.
    fn make_agent(&self) -> Sandbox {
        let made = agents::create(
            self.directory.as_ref(),
            &self.keys,
            "CI sandbox",
            &[(self.notes.drive.id, DriveAccess::ReadWrite)],
        )
        .unwrap();
        let token = AgentToken::parse(&made.token.expose()).unwrap();
        let directory = Arc::new(self.directory.as_agent(token.api_key()));
        Sandbox {
            id: made.agent.id,
            token,
            directory,
        }
    }

    fn remove(&self, agent: &Sandbox) {
        agents::remove(self.directory.as_ref(), &self.notes.workspace_id, &agent.id).unwrap();
    }

    /// "Notes" as a Mac of the account opens it now.
    fn open(&self) -> NamedDrive {
        drives::open(self.directory.as_ref(), &self.keys, "Notes").unwrap()
    }

    fn members_directory(&self) -> Arc<dyn HeadDirectory> {
        Arc::clone(&self.directory) as Arc<dyn DriveDirectory> as _
    }

    fn head(&self) -> Option<Head> {
        self.directory.head(&self.notes.drive.id).unwrap()
    }

    /// The Drive Key Generation "Notes" is at, and whether it needs a new one.
    fn generation(&self) -> (u32, bool) {
        let drive = self
            .directory
            .drives()
            .into_iter()
            .find(|d| d.drive_id == self.notes.drive.id)
            .unwrap();
        (drive.generation, drive.needs_generation)
    }

    /// `name` in "Notes" at its Head now, read with `drive`'s keys.
    fn read_with(&self, drive: &NamedDrive, name: &str) -> slashfs_core::Result<Vec<u8>> {
        let head = self.head().expect("the Drive has a Head");
        slashfs_core::cat(self.storage.as_ref(), &drive.drive, head, name)
    }

    /// Waits until `name` in "Notes" reads as `content` with the newest keys.
    fn wait_for(&self, name: &str, content: &[u8]) {
        eventually(&format!("{name} lands"), || {
            self.head().is_some()
                && self
                    .read_with(&self.open(), name)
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

fn unmount(handle: MountHandle) {
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();
}

#[test]
fn removing_an_agent_makes_a_mounted_mac_start_a_new_generation_the_agent_cant_open() {
    let world = World::new();
    let leaving = world.make_agent();
    let staying = world.make_agent();
    let kept_by_leaving =
        agents::open(leaving.directory.as_ref(), &leaving.token, "Notes").unwrap();
    let mac = Machine::new();
    let mount = mac.mount(&world.storage, world.members_directory(), world.open());
    mac.save("Notes", "before.txt", b"before the removal");
    world.wait_for("before.txt", b"before the removal");

    world.remove(&leaving);
    eventually("the Mac makes generation 2", || {
        world.generation() == (2, false)
    });
    mac.save("Notes", "after.txt", b"after the removal");
    world.wait_for("after.txt", b"after the removal");

    // The key the removed Agent kept opens nothing Committed since.
    assert!(world.read_with(&kept_by_leaving, "after.txt").is_err());
    assert!(world.read_with(&kept_by_leaving, "before.txt").is_err());
    // The newest key still opens what was Committed before.
    let newest = world.open();
    assert_eq!(newest.generation, 2);
    assert_eq!(
        world.read_with(&newest, "before.txt").unwrap(),
        b"before the removal"
    );
    // The Agent left was sealed the new generation.
    let theirs = agents::open(staying.directory.as_ref(), &staying.token, "Notes").unwrap();
    assert_eq!(theirs.generation, 2);
    assert_eq!(
        world.read_with(&theirs, "after.txt").unwrap(),
        b"after the removal"
    );
    unmount(mount);
}

#[test]
fn an_agents_mount_takes_the_new_generation_and_its_commits_land() {
    let world = World::new();
    let leaving = world.make_agent();
    let staying = world.make_agent();
    let sandbox = Machine::new();
    let agent_mount = sandbox.mount(
        &world.storage,
        Arc::clone(&staying.directory) as _,
        agents::open(staying.directory.as_ref(), &staying.token, "Notes").unwrap(),
    );
    let mac = Machine::new();
    let mac_mount = mac.mount(&world.storage, world.members_directory(), world.open());

    world.remove(&leaving);
    eventually("the Mac makes generation 2", || {
        world.generation() == (2, false)
    });
    sandbox.save("Notes", "agent.txt", b"by the Agent, sealed anew");

    world.wait_for("agent.txt", b"by the Agent, sealed anew");
    let after = world.open();
    assert_eq!(after.generation, 2);
    for mount in [agent_mount, mac_mount] {
        unmount(mount);
    }
}

#[test]
fn two_macs_that_make_the_new_generation_at_once_leave_exactly_one() {
    let world = World::new();
    let leaving = world.make_agent();
    let (first, second) = (Machine::new(), Machine::new());
    let a = first.mount(&world.storage, world.members_directory(), world.open());
    let b = second.mount(&world.storage, world.members_directory(), world.open());

    world.remove(&leaving);
    eventually("a Mac makes generation 2", || {
        world.generation() == (2, false)
    });
    first.save("Notes", "first.txt", b"from the first Mac");
    second.save("Notes", "second.txt", b"from the second Mac");

    world.wait_for("first.txt", b"from the first Mac");
    world.wait_for("second.txt", b"from the second Mac");
    assert_eq!(world.generation(), (2, false));
    let drive = world
        .directory
        .drives()
        .into_iter()
        .find(|d| d.drive_id == world.notes.drive.id)
        .unwrap();
    assert_eq!(drive.previous_keys.len(), 1);
    for mount in [a, b] {
        unmount(mount);
    }
}

#[test]
fn a_commit_made_before_the_mount_hears_of_the_new_generation_is_sealed_again_and_lands() {
    let world = World::new();
    let leaving = world.make_agent();
    let kept_by_leaving =
        agents::open(leaving.directory.as_ref(), &leaving.token, "Notes").unwrap();
    let mac = Machine::new();
    let mount = mac.mount(&world.storage, world.members_directory(), world.open());
    // The Mac hears nothing: the new generation is made elsewhere.
    world.directory.cut_live_sync();
    world.remove(&leaving);
    let elsewhere = world.open();
    generations::catch_up(
        world.directory.as_ref(),
        &elsewhere.opener,
        &elsewhere.drive.id,
    )
    .unwrap();
    assert_eq!(world.generation(), (2, false));

    mac.save("Notes", "late.txt", b"saved with the old keys");

    world.wait_for("late.txt", b"saved with the old keys");
    assert!(world.read_with(&kept_by_leaving, "late.txt").is_err());
    world.directory.restore_live_sync();
    unmount(mount);
}

#[test]
fn a_drive_whose_agent_was_removed_while_nothing_was_mounted_catches_up_when_a_mac_mounts_it() {
    let world = World::new();
    let leaving = world.make_agent();
    world.remove(&leaving);
    assert_eq!(world.generation(), (1, true));

    let mac = Machine::new();
    let mount = mac.mount(&world.storage, world.members_directory(), world.open());

    eventually("the Mac makes generation 2", || {
        world.generation() == (2, false)
    });
    unmount(mount);
}
