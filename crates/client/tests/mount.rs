//! Mounting and unmounting Drives through `slashfs-client`'s public API, against the fake
//! mount adapter, the in-memory Coordinator and an in-RAM 0G. Nothing here mounts for real:
//! that would set off macOS's network-volume prompt (ADR-0001). `slashfs-nfs`'s real-mount
//! tests cover the NFS server.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slashfs_client::drives::{self, DriveDirectory, NamedDrive};
use slashfs_client::holder::kept_holder;
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{
    self, AlreadyMounted, Cancelled, ChangesLost, LossReason, MountEnv, MountEvent, MountHandle,
    MountOptions, MountPhase, MountState, ReadOnlyReason, TakeOverPhase, Timings,
};
use slashfs_client::records::{DirRecords, RecordStore, take_lost_pending};
use slashfs_client::testing::{
    FakeDirectory, FakeMemoryPressure, FakeMounts, MemoryRecords, MemorySecrets,
};
use slashfs_core::lease::LeaseConfig;
use slashfs_core::storage::TxSeq;
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::ReaderConfig;
use slashfs_core::{CommitConfig, Storage};

/// Mount timings fast enough for tests. Commits wait a minute for changes to go idle, so
/// what is saved stays Pending until the Drive is unmounted, or handed over.
fn quick() -> Timings {
    Timings {
        mount_poll: Duration::from_millis(5),
        unmount_patience: Duration::from_millis(50),
        unmount_retry: Duration::from_millis(5),
        drain_poll: Duration::from_millis(5),
        drain_note: Duration::from_secs(60),
        linger: Duration::from_millis(30),
        memory_poll: Duration::from_millis(50),
        lease: LeaseConfig {
            renew_every: Duration::from_millis(20),
            poll: Duration::from_millis(10),
        },
        commit: CommitConfig {
            idle: Duration::from_secs(60),
            retry: Duration::from_millis(10),
            max_retry: Duration::from_millis(10),
            ..CommitConfig::default()
        },
    }
}

/// The fake 0G, which can be cut off.
#[derive(Default)]
struct Net {
    store: FakeStorage,
    down: AtomicBool,
}

impl Net {
    fn go_down(&self) {
        self.down.store(true, Ordering::SeqCst);
    }
}

impl Storage for Net {
    fn commit(
        &self,
        drive_id: &[u8; 32],
        packs: &[slashfs_core::pack::Pack],
    ) -> slashfs_core::Result<Vec<TxSeq>> {
        if self.down.load(Ordering::SeqCst) {
            return Err(slashfs_core::Error::Storage("the network is down".into()));
        }
        self.store.commit(drive_id, packs)
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> slashfs_core::Result<Vec<u8>> {
        self.store.read_range(tx_seq, offset, length)
    }
}

/// One Mac: its mount table, its status sockets and a folder to mount in.
struct Mac {
    env: Arc<MountEnv<Arc<FakeMounts>>>,
    mounts: Arc<FakeMounts>,
    home: tempfile::TempDir,
    _sockets: tempfile::TempDir,
}

impl Mac {
    fn new() -> Self {
        let mounts = Arc::new(FakeMounts::default());
        let sockets = tempfile::tempdir().unwrap();
        let env = Arc::new(MountEnv {
            adapter: Arc::clone(&mounts),
            status_dir: sockets.path().join("slashfs"),
            memory: Arc::new(FakeMemoryPressure::default()),
            reader: ReaderConfig::default(),
            timings: quick(),
        });
        Self {
            env,
            mounts,
            home: tempfile::tempdir().unwrap(),
            _sockets: sockets,
        }
    }

    fn mountpoint(&self) -> PathBuf {
        self.home.path().join("slashfs").join("Drive")
    }

    fn options(&self) -> MountOptions {
        MountOptions::new(self.mountpoint())
    }
}

/// One account with one Drive, on one Coordinator and one 0G.
struct World {
    net: Arc<Net>,
    directory: Arc<FakeDirectory>,
    keys: MasterKeys,
    drive: NamedDrive,
}

impl World {
    fn new() -> Self {
        let directory = Arc::new(FakeDirectory::default());
        let keys = Arc::new(MemorySecrets::default()).master_keys();
        let drive = drives::init(directory.as_ref(), &keys, "Drive")
            .unwrap()
            .drive;
        Self {
            net: Arc::new(Net::default()),
            directory,
            keys,
            drive,
        }
    }

    fn id(&self) -> [u8; 32] {
        self.drive.drive.id
    }

    fn head(&self) -> Option<slashfs_core::Head> {
        self.directory.drives()[0].head
    }

    /// Mounts the Drive on `mac`, keeping what the mount reports.
    fn mount(&self, mac: &Mac, options: MountOptions) -> (MountHandle, Events) {
        self.mount_drive(mac, self.drive.clone(), options)
    }

    /// Mounts `drive`, as opened from the Coordinator, on `mac`.
    fn mount_drive(
        &self,
        mac: &Mac,
        drive: NamedDrive,
        options: MountOptions,
    ) -> (MountHandle, Events) {
        let events = Events::default();
        let handle = mount::start(
            &mac.env,
            Arc::clone(&self.net),
            Arc::clone(&self.directory) as Arc<dyn DriveDirectory>,
            drive,
            options,
            {
                let events = events.clone();
                move |event| events.0.lock().unwrap().push(event)
            },
        )
        .unwrap();
        (handle, events)
    }
}

/// What a mount reported, in order.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<MountEvent>>>);

impl Events {
    fn all(&self) -> Vec<MountEvent> {
        self.0.lock().unwrap().clone()
    }

    fn saw(&self, wanted: &MountEvent) -> bool {
        self.all().contains(wanted)
    }
}

/// Waits up to 5 s for `done`.
fn eventually(what: &str, done: impl Fn() -> bool) {
    let give_up = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < give_up, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn serving(handle: &MountHandle) {
    let control = handle.control();
    eventually("the Drive is mounted", || {
        control.phase() == MountPhase::Serving
    });
}

#[test]
fn a_drive_mounts_writable_and_unmounting_waits_until_what_was_saved_is_committed() {
    let (world, mac) = (World::new(), Mac::new());
    let (handle, events) = world.mount(&mac, mac.options());
    serving(&handle);
    assert_eq!(handle.status().state, MountState::Writable);
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();
    assert_eq!(handle.status().pending_bytes, 5);

    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();

    assert!(world.head().is_some(), "the save was Committed");
    assert_eq!(world.directory.lease_holder(&world.id()), None);
    assert_eq!(mac.mounts.read_only(&mac.mountpoint()), None);
    let events = events.all();
    assert!(events.contains(&MountEvent::Unmounted {
        mountpoint: mac.mountpoint().canonicalize().unwrap()
    }));
    assert_eq!(events.last(), Some(&MountEvent::AllCommitted));
}

#[test]
fn a_new_accounts_first_drive_reads_its_files_back_after_a_remount() {
    let (world, mac) = (World::new(), Mac::new());
    let (handle, _) = world.mount(&mac, mac.options());
    serving(&handle);
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();

    // Opened afresh, through the personal Workspace Key the Coordinator keeps wrapped.
    let reopened = drives::open(world.directory.as_ref(), &world.keys, "Drive").unwrap();
    let (handle, _) = world.mount_drive(&mac, reopened, mac.options());
    serving(&handle);

    assert_eq!(
        mac.mounts.read(&mac.mountpoint(), "a.txt").unwrap(),
        b"hello"
    );
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();
}

#[test]
fn a_drive_another_mac_writes_to_mounts_read_only_and_says_as_of_when() {
    let (world, mac) = (World::new(), Mac::new());
    world.directory.lease_to_another_device(&world.id());
    let (handle, events) = world.mount(&mac, mac.options());
    serving(&handle);

    let status = handle.status();

    assert_eq!(
        status.state,
        MountState::ReadOnly(ReadOnlyReason::HeldElsewhere)
    );
    assert!(status.head_as_of.is_some());
    assert_eq!(mac.mounts.read_only(&mac.mountpoint()), Some(true));
    assert!(
        mac.mounts
            .save(&mac.mountpoint(), "a.txt", b"hello")
            .is_err()
    );
    assert!(matches!(
        events.all().first(),
        Some(MountEvent::HeldElsewhere { .. })
    ));
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();
}

#[test]
fn a_take_over_waits_for_the_writing_mac_to_commit_then_mounts_writable_from_its_head() {
    let world = World::new();
    let (first, second) = (Mac::new(), Mac::new());
    let (writing, writing_events) = world.mount(&first, first.options());
    serving(&writing);
    first
        .mounts
        .save(&first.mountpoint(), "a.txt", b"hello")
        .unwrap();

    let (taking, taking_events) = world.mount(
        &second,
        MountOptions {
            take_over: true,
            ..second.options()
        },
    );
    serving(&taking);
    let status = writing.status();

    assert_eq!(taking.status().state, MountState::Writable);
    assert!(matches!(
        taking_events.all()[..],
        [
            MountEvent::TakeOverWaiting { .. },
            MountEvent::TookOver,
            MountEvent::Mounted {
                read_only: false,
                ..
            }
        ]
    ));
    // The first Mac Committed what it had saved before it let go.
    let handed_over = writing_events.all();
    assert!(handed_over.contains(&MountEvent::HandingOver));
    assert!(handed_over.contains(&MountEvent::HandedOver));
    assert_eq!(
        status.state,
        MountState::ReadOnly(ReadOnlyReason::HeldElsewhere)
    );
    assert!(!status.pending);
    let committed = status.last_commit.expect("the save was Committed");
    assert_eq!(status.head_as_of, Some(committed.at));
    assert!(world.head().is_some());
    for (mac, handle) in [(&first, writing), (&second, taking)] {
        handle.control().unmount(false).unwrap();
        handle.wait().unwrap();
        assert_eq!(mac.mounts.read_only(&mac.mountpoint()), None);
    }
}

#[test]
fn a_mac_handing_the_drive_over_is_read_only_while_it_still_commits() {
    let world = World::new();
    let (first, second) = (Mac::new(), Mac::new());
    let (writing, writing_events) = world.mount(&first, first.options());
    serving(&writing);
    world.net.go_down();
    first
        .mounts
        .save(&first.mountpoint(), "a.txt", b"hello")
        .unwrap();

    let (taking, _) = world.mount(
        &second,
        MountOptions {
            take_over: true,
            ..second.options()
        },
    );
    eventually("the first Mac starts handing over", || {
        writing_events.saw(&MountEvent::HandingOver)
    });
    let status = writing.status();

    assert_eq!(
        status.state,
        MountState::ReadOnly(ReadOnlyReason::HeldElsewhere)
    );
    assert_eq!(status.take_over, Some(TakeOverPhase::HandingOver));
    assert_eq!(status.pending_bytes, 5);
    assert!(
        first
            .mounts
            .save(&first.mountpoint(), "b.txt", b"no")
            .is_err()
    );
    taking.control().cancel();
    assert!(taking.wait().is_err());
    writing.control().unmount(false).unwrap();
    writing.control().discard();
    assert!(writing.wait().is_err());
}

#[test]
fn a_cancelled_take_over_mounts_nothing_and_leaves_the_drive_to_its_writer() {
    let (world, mac) = (World::new(), Mac::new());
    world.directory.lease_to_another_device(&world.id());
    let writer = world.directory.lease_holder(&world.id());
    let (handle, _) = world.mount(
        &mac,
        MountOptions {
            take_over: true,
            ..mac.options()
        },
    );
    eventually("the take-over waits", || {
        matches!(
            handle.status().take_over,
            Some(TakeOverPhase::Waiting { .. })
        )
    });
    assert_eq!(handle.status().state, MountState::NotMounted);

    handle.control().cancel();
    let err = handle.wait().unwrap_err();

    assert!(err.downcast_ref::<Cancelled>().is_some(), "{err:#}");
    assert_eq!(mac.mounts.read_only(&mac.mountpoint()), None);
    assert_eq!(world.directory.lease_holder(&world.id()), writer);
}

#[test]
fn a_mount_that_lost_its_lease_while_offline_turns_read_only_and_cannot_commit_what_is_pending() {
    let (world, mac) = (World::new(), Mac::new());
    let (handle, events) = world.mount(&mac, mac.options());
    serving(&handle);
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();

    // Its lease ran out while it could not renew, and another Mac took the Drive.
    world.directory.lease_to_another_device(&world.id());
    eventually("the mount sees the lease is gone", || {
        events.saw(&MountEvent::LeaseLost)
    });

    let status = handle.status();
    assert_eq!(
        status.state,
        MountState::ReadOnly(ReadOnlyReason::LeaseLost)
    );
    assert!(status.blocked);
    handle.control().unmount(false).unwrap();
    let err = handle.wait().unwrap_err();
    let lost = err.downcast_ref::<ChangesLost>().expect("a ChangesLost");
    assert_eq!(lost.pending_bytes, 5);
    assert!(matches!(lost.reason, LossReason::Blocked(_)), "{lost}");
    assert_eq!(world.head(), None);
}

/// Saves `hello` into the Drive mounted on `mac` while 0G can't be reached, then unmounts
/// it, so the mount quits with 5 bytes it can't Commit.
fn quit_with_hello_stuck(world: &World, mac: &Mac, handle: &MountHandle) {
    serving(handle);
    world.net.go_down();
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();
    handle.control().unmount(false).unwrap();
    let control = handle.control();
    eventually("the mount is quitting", || {
        control.phase() == MountPhase::Quitting
    });
}

#[test]
fn quit_anyway_discards_what_is_pending_and_leaves_nothing_to_report() {
    let (world, mac) = (World::new(), Mac::new());
    let records = Arc::new(MemoryRecords::default());
    let (handle, _) = world.mount(
        &mac,
        MountOptions {
            records: Some(Arc::clone(&records) as Arc<dyn RecordStore>),
            ..mac.options()
        },
    );
    quit_with_hello_stuck(&world, &mac, &handle);
    assert_eq!(handle.status().state, MountState::NotMounted);
    assert_eq!(handle.status().pending_bytes, 5);

    handle.control().discard();
    let err = handle.wait().unwrap_err();

    let lost = err.downcast_ref::<ChangesLost>().expect("a ChangesLost");
    assert_eq!(lost.pending_bytes, 5);
    assert_eq!(lost.reason, LossReason::Discarded);
    assert_eq!(
        take_lost_pending(records.as_ref(), &world.id()).unwrap(),
        None
    );
    assert_eq!(world.directory.lease_holder(&world.id()), None);
}

#[test]
fn a_quit_that_runs_out_of_time_keeps_the_lost_pending_record_for_the_next_start() {
    let (world, mac) = (World::new(), Mac::new());
    let records = Arc::new(MemoryRecords::default());
    let (handle, _) = world.mount(
        &mac,
        MountOptions {
            records: Some(Arc::clone(&records) as Arc<dyn RecordStore>),
            ..mac.options()
        },
    );
    quit_with_hello_stuck(&world, &mac, &handle);
    // The deadline comes once a Commit has failed, as a logout can, so the loss says why
    // however slowly the mount got to quitting.
    eventually("a Commit has failed", || {
        handle.status().last_error.is_some()
    });
    handle.control().quit_by(Instant::now());

    let err = handle.wait().unwrap_err();

    let lost = err.downcast_ref::<ChangesLost>().expect("a ChangesLost");
    assert_eq!(lost.pending_bytes, 5);
    assert!(
        matches!(&lost.reason, LossReason::OutOfTime(Some(why)) if why.contains("the network is down")),
        "{lost}"
    );
    // The next start tells the user, once.
    assert_eq!(
        take_lost_pending(records.as_ref(), &world.id()).unwrap(),
        Some(5)
    );
    assert_eq!(
        take_lost_pending(records.as_ref(), &world.id()).unwrap(),
        None
    );
}

#[test]
fn a_quit_that_commits_in_time_leaves_nothing_to_report() {
    let (world, mac) = (World::new(), Mac::new());
    let records = Arc::new(MemoryRecords::default());
    let (handle, _) = world.mount(
        &mac,
        MountOptions {
            records: Some(Arc::clone(&records) as Arc<dyn RecordStore>),
            ..mac.options()
        },
    );
    serving(&handle);
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();
    handle
        .control()
        .quit_by(Instant::now() + Duration::from_secs(10));

    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();

    assert!(world.head().is_some());
    assert!(records.names().is_empty());
}

/// Leaves the Drive on `mac` as a Client killed while serving it does: mounted with no
/// server, and its Writer Lease held by `holder`.
fn crash(world: &World, mac: &Mac, holder: &slashfs_core::lease::LeaseHolder) {
    world
        .directory
        .claim_lease(&world.id(), holder, false)
        .unwrap();
    std::fs::create_dir_all(mac.mountpoint()).unwrap();
    mac.mounts
        .leave_dead_mount(&mac.mountpoint(), &mount::drive_tag(&world.id()));
}

#[test]
fn a_restart_clears_the_dead_mount_and_claims_its_lease_back_with_the_kept_holder() {
    let (world, mac) = (World::new(), Mac::new());
    let secrets = MemorySecrets::default();
    crash(&world, &mac, &kept_holder(&secrets, &world.id()).unwrap());

    let (handle, events) = world.mount(
        &mac,
        MountOptions {
            holder: kept_holder(&secrets, &world.id()).unwrap(),
            clear_dead_mount: true,
            ..mac.options()
        },
    );
    serving(&handle);

    assert_eq!(handle.status().state, MountState::Writable);
    assert!(matches!(
        events.all().first(),
        Some(MountEvent::DeadMountCleared { .. })
    ));
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();
}

#[test]
fn a_restart_without_the_kept_holder_mounts_read_only_while_the_old_lease_lasts() {
    let (world, mac) = (World::new(), Mac::new());
    crash(&world, &mac, &slashfs_core::lease::LeaseHolder::generate());

    let (handle, _) = world.mount(
        &mac,
        MountOptions {
            clear_dead_mount: true,
            ..mac.options()
        },
    );
    serving(&handle);

    assert_eq!(
        handle.status().state,
        MountState::ReadOnly(ReadOnlyReason::HeldElsewhere)
    );
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();
}

#[test]
fn a_start_force_unmounts_every_dead_mount_and_leaves_served_ones() {
    let (world, mac) = (World::new(), Mac::new());
    let (served, _) = world.mount(&mac, mac.options());
    serving(&served);
    let dead = mac.home.path().join("slashfs").join("Gone");
    std::fs::create_dir_all(&dead).unwrap();
    mac.mounts.leave_dead_mount(&dead, "0badf00d");

    let cleared = mount::clear_dead_mounts(&mac.env).unwrap();

    assert_eq!(cleared, vec![dead.canonicalize().unwrap()]);
    let left: Vec<PathBuf> = mount::mounted_drives(&mac.env)
        .unwrap()
        .into_iter()
        .map(|m| m.mountpoint)
        .collect();
    assert_eq!(left, vec![mac.mountpoint().canonicalize().unwrap()]);
    served.control().unmount(false).unwrap();
    served.wait().unwrap();
}

#[test]
fn a_mountpoint_left_with_a_dead_mount_is_refused_unless_it_is_cleared() {
    let (world, mac) = (World::new(), Mac::new());
    crash(&world, &mac, &slashfs_core::lease::LeaseHolder::generate());

    let (handle, _) = world.mount(&mac, mac.options());

    let err = handle.wait().unwrap_err();
    assert!(
        format!("{err:#}").contains("is already mounted at"),
        "{err:#}"
    );
}

#[test]
fn a_second_mount_of_a_drive_on_one_mac_is_refused() {
    let (world, mac) = (World::new(), Mac::new());
    let (first, _) = world.mount(&mac, mac.options());
    serving(&first);

    let elsewhere = mac.home.path().join("other");
    let (second, _) = world.mount(&mac, MountOptions::new(&elsewhere));

    let err = second.wait().unwrap_err();
    assert!(err.downcast_ref::<AlreadyMounted>().is_some(), "{err:#}");
    assert!(mount::is_mounted_here(&mac.env, &world.id()));
    first.control().unmount(false).unwrap();
    first.wait().unwrap();
    assert!(!mount::is_mounted_here(&mac.env, &world.id()));
}

#[test]
fn unmounting_from_another_process_returns_once_what_was_saved_is_committed() {
    let (world, mac) = (World::new(), Mac::new());
    let (handle, _) = world.mount(&mac, mac.options());
    serving(&handle);
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();
    let mounted = mount::find_mounted(&mac.env, &mac.mountpoint())
        .unwrap()
        .expect("the Drive is in the mount table");
    let status = mount::query(&mac.env, &mounted)
        .unwrap()
        .expect("it answers");
    assert_eq!(status.drive, "Drive");
    assert_eq!(status.pending_bytes, 5);

    mount::unmount(&mac.env, &mounted, false, |_| {}).unwrap();

    assert!(world.head().is_some(), "Committed before unmount returned");
    assert!(mount::mounted_drives(&mac.env).unwrap().is_empty());
    handle.wait().unwrap();
}

#[test]
fn the_status_sockets_folder_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let (world, mac) = (World::new(), Mac::new());
    let (handle, _) = world.mount(&mac, mac.options());
    serving(&handle);

    let folder = std::fs::metadata(&mac.env.status_dir).unwrap();

    assert_eq!(folder.permissions().mode() & 0o777, 0o700);
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();
}

#[test]
fn a_drive_with_files_open_unmounts_only_when_forced() {
    let (world, mac) = (World::new(), Mac::new());
    let (handle, _) = world.mount(&mac, mac.options());
    serving(&handle);
    mac.mounts.set_busy(true);

    assert!(handle.control().unmount(false).is_err());
    assert_eq!(handle.control().phase(), MountPhase::Serving);
    handle.control().unmount(true).unwrap();

    handle.wait().unwrap();
}

#[test]
fn ejecting_the_drive_in_finder_unmounts_it_like_any_unmount() {
    let (world, mac) = (World::new(), Mac::new());
    let (handle, events) = world.mount(&mac, mac.options());
    serving(&handle);
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();

    mac.mounts.eject(&mac.mountpoint());
    handle.wait().unwrap();

    assert!(world.head().is_some());
    assert!(matches!(
        events.all().last(),
        Some(MountEvent::AllCommitted)
    ));
}

#[test]
fn a_missing_mountpoint_is_created() {
    let mac = Mac::new();
    let wanted = mac.mountpoint();

    let prepared = mount::prepare_mountpoint(&mac.env.adapter, &wanted).unwrap();

    assert!(wanted.is_dir());
    assert_eq!(prepared, wanted.canonicalize().unwrap());
}

#[test]
fn a_mountpoint_holding_only_a_finder_ds_store_counts_as_empty() {
    // Finder leaves one in ~/slashfs/<name> if it shows the folder while nothing is
    // mounted; that must not block the next mount.
    let mac = Mac::new();
    std::fs::create_dir_all(mac.mountpoint()).unwrap();
    std::fs::write(mac.mountpoint().join(".DS_Store"), b"finder").unwrap();

    assert!(mount::prepare_mountpoint(&mac.env.adapter, &mac.mountpoint()).is_ok());
}

#[test]
fn a_mountpoint_holding_a_file_is_refused() {
    let mac = Mac::new();
    std::fs::create_dir_all(mac.mountpoint()).unwrap();
    std::fs::write(mac.mountpoint().join("keep.txt"), b"mine").unwrap();

    let err = mount::prepare_mountpoint(&mac.env.adapter, &mac.mountpoint()).unwrap_err();

    assert!(format!("{err:#}").contains("not empty"), "{err:#}");
}

#[test]
fn records_kept_in_a_folder_read_back_and_go_when_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let records = DirRecords::new(dir.path().join("slashfs"));
    assert_eq!(records.load("a").unwrap(), None);

    records.save("a", b"one").unwrap();

    assert_eq!(records.load("a").unwrap().as_deref(), Some(&b"one"[..]));
    records.delete("a").unwrap();
    records.delete("a").unwrap();
    assert_eq!(records.load("a").unwrap(), None);
}
