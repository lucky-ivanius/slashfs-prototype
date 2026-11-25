//! Agents through `slashfs-client`'s public API (SPEC §5.6, ADR-0018): an Admin makes one
//! for chosen Drives, the token mounts them in a sandbox, and removing the Agent cuts it off.
//! It runs against the in-memory Coordinator, the fake mount adapter and an in-RAM 0G.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use slashfs_client::agents::{self, AgentDirectory, AgentError, AgentToken};
use slashfs_client::drives::{self, DriveDirectory, HeadDirectory, NamedDrive};
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{self, MountEnv, MountHandle, MountOptions, MountState, Timings};
use slashfs_client::testing::{FakeDirectory, FakeMemoryPressure, FakeMounts, MemorySecrets};
use slashfs_core::coordinator::{CoordinatorError, DriveAccess};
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
}

/// An Admin's account with Drives "Notes" and "Secret", on one Coordinator and one 0G.
struct World {
    storage: Arc<FakeStorage>,
    directory: Arc<FakeDirectory>,
    keys: MasterKeys,
    notes: NamedDrive,
    secret: NamedDrive,
}

impl World {
    fn new() -> Self {
        let directory = Arc::new(FakeDirectory::default());
        let keys = Arc::new(MemorySecrets::default()).master_keys();
        let notes = drives::init(directory.as_ref(), &keys, "Notes").unwrap();
        let secret = drives::init(directory.as_ref(), &keys, "Secret").unwrap();
        Self {
            storage: Arc::new(FakeStorage::new()),
            directory,
            keys,
            notes,
            secret,
        }
    }

    /// Makes an Agent for `choices`, as "New Agent…" in the app does, and returns its token.
    fn make_agent(&self, choices: &[(&NamedDrive, DriveAccess)]) -> AgentToken {
        let choices: Vec<_> = choices.iter().map(|(d, a)| (d.drive.id, *a)).collect();
        agents::create(self.directory.as_ref(), &self.keys, "CI sandbox", &choices)
            .unwrap()
            .token
    }

    /// The Coordinator as the sandbox reaches it, with only the token's text, as
    /// `SLASHFS_AGENT_TOKEN` gives it.
    fn sandbox(&self, token: &AgentToken) -> (AgentToken, Arc<dyn AgentDirectory>) {
        let token = AgentToken::parse(&token.expose()).unwrap();
        let directory = Arc::new(self.directory.as_agent(token.api_key()));
        (token, directory)
    }

    /// The content of `name` in `drive` at its Head now, as the Admin's Mac reads it.
    fn read(&self, drive: &NamedDrive, name: &str) -> Vec<u8> {
        let head = self.head(drive).expect("the Drive has a Head");
        slashfs_core::cat(self.storage.as_ref(), &drive.drive, head, name).unwrap()
    }

    fn head(&self, drive: &NamedDrive) -> Option<Head> {
        self.directory.head(&drive.drive.id).unwrap()
    }
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let give_up = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < give_up, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn agent_error(err: &anyhow::Error) -> Option<&AgentError> {
    err.downcast_ref::<AgentError>()
}

#[test]
fn a_token_made_by_the_admin_mounts_its_drives_and_is_refused_for_every_other_drive() {
    let world = World::new();
    let made = world.make_agent(&[(&world.notes, DriveAccess::ReadWrite)]);
    let (token, directory) = world.sandbox(&made);

    let reached = agents::drives(directory.as_ref(), &token).unwrap();
    let notes = agents::open(directory.as_ref(), &token, "Notes").unwrap();
    let secret = agents::open(directory.as_ref(), &token, "Secret").unwrap_err();

    assert_eq!(
        reached.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
        ["Notes"]
    );
    assert_eq!(notes.drive.id, world.notes.drive.id);
    assert_eq!(notes.access, DriveAccess::ReadWrite);
    assert_eq!(
        agent_error(&secret),
        Some(&AgentError::NoSuchDrive {
            name: "Secret".into(),
            drives: vec!["Notes".into()],
        })
    );
    for refused in [
        directory.head(&world.secret.drive.id).map(drop),
        directory.live_sync(&world.secret.drive.id).map(drop),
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

    let sandbox = Machine::new();
    let mount = sandbox.mount(&world.storage, Arc::clone(&directory) as _, notes);
    sandbox
        .mounts
        .save(
            &sandbox.mountpoint("Notes"),
            "from-agent.txt",
            b"written in a sandbox",
        )
        .unwrap();
    eventually("the Agent's Commit lands", || {
        world.head(&world.notes).is_some()
    });

    assert_eq!(
        world.read(&world.notes, "from-agent.txt"),
        b"written in a sandbox"
    );
    assert!(!mount.status().read_only);
    mount.control().unmount(false).unwrap();
    mount.wait().unwrap();
}

#[test]
fn a_read_write_agent_and_a_person_write_the_same_drive_at_once_and_both_changes_land() {
    let world = World::new();
    let made = world.make_agent(&[(&world.notes, DriveAccess::ReadWrite)]);
    let (token, directory) = world.sandbox(&made);
    let sandbox = Machine::new();
    let mac = Machine::new();
    let agent_mount = sandbox.mount(
        &world.storage,
        Arc::clone(&directory) as _,
        agents::open(directory.as_ref(), &token, "Notes").unwrap(),
    );
    let person_mount = mac.mount(
        &world.storage,
        Arc::clone(&world.directory) as Arc<dyn DriveDirectory> as _,
        drives::open(world.directory.as_ref(), &world.keys, "Notes").unwrap(),
    );

    sandbox
        .mounts
        .save(&sandbox.mountpoint("Notes"), "agent.txt", b"by the Agent")
        .unwrap();
    mac.mounts
        .save(&mac.mountpoint("Notes"), "person.txt", b"by a person")
        .unwrap();

    eventually("both changes are in the Head", || {
        let Some(head) = world.head(&world.notes) else {
            return false;
        };
        let read = |name| slashfs_core::cat(world.storage.as_ref(), &world.notes.drive, head, name);
        read("agent.txt").is_ok_and(|b| b == b"by the Agent")
            && read("person.txt").is_ok_and(|b| b == b"by a person")
    });
    for mount in [agent_mount, person_mount] {
        mount.control().unmount(false).unwrap();
        mount.wait().unwrap();
    }
}

#[test]
fn a_read_only_agent_gets_read_only_errors_and_its_head_moves_are_refused() {
    let world = World::new();
    let made = world.make_agent(&[(&world.notes, DriveAccess::ReadOnly)]);
    let (token, directory) = world.sandbox(&made);
    let notes = agents::open(directory.as_ref(), &token, "Notes").unwrap();
    assert_eq!(notes.access, DriveAccess::ReadOnly);
    let sandbox = Machine::new();
    let mount = sandbox.mount(&world.storage, Arc::clone(&directory) as _, notes);

    let saved = sandbox
        .mounts
        .save(&sandbox.mountpoint("Notes"), "nope.txt", b"x")
        .unwrap_err();
    let head = Head {
        root: slashfs_core::manifest::Location {
            tx_seq: slashfs_core::storage::TxSeq(1),
            offset: 0,
            length: 1,
        },
    };
    let moved = directory
        .move_head(&world.notes.drive.id, None, head, 1)
        .unwrap_err();

    assert!(
        matches!(
            saved.downcast_ref::<slashfs_core::Error>(),
            Some(slashfs_core::Error::ReadOnly)
        ),
        "a save fails as EROFS does: {saved:#}"
    );
    assert!(
        matches!(
            moved.downcast_ref::<CoordinatorError>(),
            Some(CoordinatorError::ReadOnly(_))
        ),
        "{moved:#}"
    );
    let status = mount.status();
    assert!(status.read_only);
    assert!(!status.pending);
    assert_eq!(world.head(&world.notes), None, "nothing was Committed");
    mount.control().unmount(false).unwrap();
    mount.wait().unwrap();
}

#[test]
fn a_read_only_agent_still_sees_what_the_admin_saves() {
    let world = World::new();
    let mac = Machine::new();
    let person_mount = mac.mount(
        &world.storage,
        Arc::clone(&world.directory) as Arc<dyn DriveDirectory> as _,
        world.notes.clone(),
    );
    let made = world.make_agent(&[(&world.notes, DriveAccess::ReadOnly)]);
    let (token, directory) = world.sandbox(&made);
    let sandbox = Machine::new();
    let agent_mount = sandbox.mount(
        &world.storage,
        Arc::clone(&directory) as _,
        agents::open(directory.as_ref(), &token, "Notes").unwrap(),
    );

    mac.mounts
        .save(&mac.mountpoint("Notes"), "plan.txt", b"read this")
        .unwrap();

    eventually("the Agent's mount follows the Head", || {
        sandbox
            .mounts
            .read(&sandbox.mountpoint("Notes"), "plan.txt")
            .is_ok_and(|b| b == b"read this")
    });
    for mount in [agent_mount, person_mount] {
        mount.control().unmount(false).unwrap();
        mount.wait().unwrap();
    }
}

#[test]
fn after_removal_the_token_is_refused_on_its_next_call() {
    let world = World::new();
    let made = world.make_agent(&[(&world.notes, DriveAccess::ReadWrite)]);
    let (token, directory) = world.sandbox(&made);
    assert!(agents::drives(directory.as_ref(), &token).is_ok());
    let [agent] = agents::list(world.directory.as_ref(), &world.keys)
        .unwrap()
        .try_into()
        .unwrap();

    agents::remove(world.directory.as_ref(), &agent.workspace_id, &agent.id).unwrap();

    let err = agents::drives(directory.as_ref(), &token).unwrap_err();
    assert_eq!(
        agent_error(&err),
        Some(&AgentError::TokenRefused),
        "{err:#}"
    );
    assert!(directory.head(&world.notes.drive.id).is_err());
    assert!(
        agents::list(world.directory.as_ref(), &world.keys)
            .unwrap()
            .is_empty()
    );
    let again =
        agents::remove(world.directory.as_ref(), &agent.workspace_id, &agent.id).unwrap_err();
    assert!(matches!(
        again.downcast_ref::<CoordinatorError>(),
        Some(CoordinatorError::AgentNotFound(_))
    ));
}

#[test]
fn the_admin_sees_each_agent_with_its_drive_names_access_and_last_connection() {
    let world = World::new();
    let before = SystemTime::now();
    let made = world.make_agent(&[
        (&world.notes, DriveAccess::ReadWrite),
        (&world.secret, DriveAccess::ReadOnly),
    ]);

    let [fresh] = agents::list(world.directory.as_ref(), &world.keys)
        .unwrap()
        .try_into()
        .unwrap();
    let (token, directory) = world.sandbox(&made);
    agents::drives(directory.as_ref(), &token).unwrap();
    let [connected] = agents::list(world.directory.as_ref(), &world.keys)
        .unwrap()
        .try_into()
        .unwrap();

    assert_eq!(fresh.name, "CI sandbox");
    assert_eq!(fresh.workspace_id, slashfs_client::testing::TEST_USER);
    assert_eq!(
        fresh
            .drives
            .iter()
            .map(|d| (d.name.as_deref(), d.access))
            .collect::<Vec<_>>(),
        [
            (Some("Notes"), DriveAccess::ReadWrite),
            (Some("Secret"), DriveAccess::ReadOnly)
        ]
    );
    assert!(fresh.created_at >= before);
    assert_eq!(fresh.last_connected_at, None);
    assert!(connected.last_connected_at.is_some_and(|at| at >= before));
}

#[test]
fn each_drive_key_is_sealed_to_the_agent_and_the_coordinator_never_sees_it() {
    let world = World::new();
    let made = world.make_agent(&[(&world.notes, DriveAccess::ReadWrite)]);

    let [(_, grants)] = world.directory.agent_grants().try_into().unwrap();
    let [grant] = grants.try_into().unwrap();
    let key = world.notes.drive.keys.newest().to_bytes();

    assert_eq!(grant.generation, world.notes.generation);
    assert!(!grant.sealed_key.windows(32).any(|w| w == key));
    assert!(
        !grant.sealed_key.windows(5).any(|w| w == b"Notes"),
        "the Drive's name is sealed too"
    );
    assert_eq!(
        world
            .directory
            .agents(slashfs_client::testing::TEST_USER)
            .unwrap()[0]
            .public_key,
        made.public_key()
    );
}

#[test]
fn making_an_agent_refuses_a_bad_name_no_drives_or_a_drive_this_mac_does_not_open() {
    let world = World::new();
    let notes = [(world.notes.drive.id, DriveAccess::ReadOnly)];
    let unknown = [([9u8; 32], DriveAccess::ReadOnly)];

    let refused = [
        agents::create(world.directory.as_ref(), &world.keys, " ", &notes).unwrap_err(),
        agents::create(world.directory.as_ref(), &world.keys, "bot", &[]).unwrap_err(),
        agents::create(world.directory.as_ref(), &world.keys, "bot", &unknown).unwrap_err(),
    ];

    assert!(matches!(
        agent_error(&refused[0]),
        Some(AgentError::InvalidName { .. })
    ));
    assert_eq!(agent_error(&refused[1]), Some(&AgentError::NoDrives));
    assert_eq!(agent_error(&refused[2]), Some(&AgentError::NotYourDrive));
    assert!(
        world.directory.agent_grants().is_empty(),
        "nothing was made"
    );
}

#[test]
fn a_token_whose_key_was_sealed_to_someone_else_does_not_open_its_drives() {
    let world = World::new();
    let made = world.make_agent(&[(&world.notes, DriveAccess::ReadWrite)]);
    let other = world.make_agent(&[(&world.notes, DriveAccess::ReadWrite)]);
    // The first Agent's API key with the second Agent's secret key: the token is
    // `sfagent1_` and the secret key followed by the API key, in URL-safe base64.
    let body = |token: &AgentToken| {
        URL_SAFE_NO_PAD
            .decode(token.expose().trim_start_matches("sfagent1_"))
            .unwrap()
    };
    let mixed = [&body(&other)[..32], &body(&made)[32..]].concat();
    let mixed = AgentToken::parse(&format!("sfagent1_{}", URL_SAFE_NO_PAD.encode(mixed))).unwrap();
    let directory = world.directory.as_agent(mixed.api_key());

    let err = agents::drives(&directory, &mixed).unwrap_err();

    assert_eq!(agent_error(&err), Some(&AgentError::KeyDoesNotOpen));
}
