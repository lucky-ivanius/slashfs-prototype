//! Mounting and unmounting Drives through `slashfs-client`'s public API, against the fake
//! mount adapter, the in-memory Coordinator and an in-RAM 0G. Nothing here mounts for real:
//! that would set off macOS's network-volume prompt (ADR-0001). `slashfs-nfs`'s real-mount
//! tests cover the NFS server.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slashfs_client::drives::{self, DriveDirectory, NamedDrive};
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{
    self, AlreadyMounted, ChangesLost, LossReason, MountEnv, MountEvent, MountHandle, MountOptions,
    MountPhase, MountState, Timings,
};
use slashfs_client::records::{DirRecords, RecordStore, take_lost_pending};
use slashfs_client::testing::{
    FakeDirectory, FakeMemoryPressure, FakeMounts, MemoryRecords, MemorySecrets,
};
use slashfs_core::storage::TxSeq;
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::ReaderConfig;
use slashfs_core::{CommitConfig, Storage};

/// Mount timings fast enough for tests. Commits wait a minute for changes to go idle, so
/// what is saved stays Pending until the Drive is unmounted.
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
            idle: Duration::from_secs(60),
            retry: Duration::from_millis(10),
            max_retry: Duration::from_millis(10),
            ..CommitConfig::default()
        },
        live_poll: Duration::from_millis(5),
        live_retry: Duration::from_millis(5),
        live_max_retry: Duration::from_millis(20),
    }
}

/// [`quick`], with Commits that start 20 ms after the last change.
fn eager() -> Timings {
    Timings {
        commit: CommitConfig {
            idle: Duration::from_millis(20),
            ..quick().commit
        },
        ..quick()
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
        Self::with(quick())
    }

    fn with(timings: Timings) -> Self {
        let mounts = Arc::new(FakeMounts::default());
        let sockets = tempfile::tempdir().unwrap();
        let env = Arc::new(MountEnv {
            adapter: Arc::clone(&mounts),
            status_dir: sockets.path().join("slashfs"),
            memory: Arc::new(FakeMemoryPressure::default()),
            reader: ReaderConfig::default(),
            timings,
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
fn a_drive_mounts_and_unmounting_waits_until_what_was_saved_is_committed() {
    let (world, mac) = (World::new(), Mac::new());
    let (handle, events) = world.mount(&mac, mac.options());
    serving(&handle);
    assert_eq!(handle.status().state, MountState::Mounted);
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();
    assert_eq!(handle.status().pending_bytes, 5);

    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();

    assert!(world.head().is_some(), "the save was Committed");
    assert!(!mac.mounts.is_mounted(&mac.mountpoint()));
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

/// Unmounts `handle` and waits until what it saved is Committed.
fn unmount(handle: MountHandle) {
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();
}

#[test]
fn two_macs_write_different_files_to_one_drive_at_once_and_a_third_sees_both() {
    let world = World::new();
    let (first, second, third) = (Mac::new(), Mac::new(), Mac::new());
    let (a, _) = world.mount(&first, first.options());
    let (b, _) = world.mount(&second, second.options());
    serving(&a);
    serving(&b);
    assert_eq!(b.status().state, MountState::Mounted);

    first
        .mounts
        .save(&first.mountpoint(), "from-first.txt", b"first")
        .unwrap();
    second
        .mounts
        .save(&second.mountpoint(), "from-second.txt", b"second")
        .unwrap();
    unmount(a);
    unmount(b);

    let reopened = drives::open(world.directory.as_ref(), &world.keys, "Drive").unwrap();
    let (c, _) = world.mount_drive(&third, reopened, third.options());
    serving(&c);
    assert_eq!(
        third
            .mounts
            .read(&third.mountpoint(), "from-first.txt")
            .unwrap(),
        b"first"
    );
    assert_eq!(
        third
            .mounts
            .read(&third.mountpoint(), "from-second.txt")
            .unwrap(),
        b"second"
    );
    unmount(c);
}

#[test]
fn when_two_macs_save_one_file_the_later_commit_is_the_one_in_the_head() {
    let world = World::new();
    let (first, second, third) = (Mac::new(), Mac::new(), Mac::new());
    let (a, _) = world.mount(&first, first.options());
    let (b, _) = world.mount(&second, second.options());
    serving(&a);
    serving(&b);

    first
        .mounts
        .save(&first.mountpoint(), "notes.md", b"from the first Mac")
        .unwrap();
    unmount(a);
    second
        .mounts
        .save(
            &second.mountpoint(),
            "notes.md",
            b"from the second Mac, later",
        )
        .unwrap();
    unmount(b);

    let (c, _) = world.mount(&third, third.options());
    serving(&c);
    assert_eq!(
        third.mounts.read(&third.mountpoint(), "notes.md").unwrap(),
        b"from the second Mac, later"
    );
    unmount(c);
}

#[test]
fn a_mount_starts_from_the_head_the_drive_has_now_not_the_one_it_was_listed_with() {
    let world = World::new();
    let (first, second) = (Mac::new(), Mac::new());
    // Listed before the first Mac Committed anything, so it carries no Head.
    let listed = world.drive.clone();
    let (a, _) = world.mount(&first, first.options());
    serving(&a);
    first
        .mounts
        .save(&first.mountpoint(), "a.txt", b"hello")
        .unwrap();
    unmount(a);

    let (b, _) = world.mount_drive(&second, listed, second.options());
    serving(&b);

    assert_eq!(
        second.mounts.read(&second.mountpoint(), "a.txt").unwrap(),
        b"hello"
    );
    unmount(b);
}

/// The content of `name` on the Drive mounted on `mac`, if it has such a file.
fn read(mac: &Mac, name: &str) -> Option<Vec<u8>> {
    mac.mounts.read(&mac.mountpoint(), name).ok()
}

#[test]
fn a_file_saved_on_one_mac_shows_on_another_within_seconds_without_a_remount() {
    let world = World::new();
    let (first, second) = (Mac::with(eager()), Mac::new());
    let (a, _) = world.mount(&first, first.options());
    let (b, _) = world.mount(&second, second.options());
    serving(&a);
    serving(&b);

    first
        .mounts
        .save(&first.mountpoint(), "notes.md", b"from the first Mac")
        .unwrap();

    eventually("the first Mac's save shows on the second", || {
        read(&second, "notes.md").as_deref() == Some(b"from the first Mac")
    });
    unmount(a);
    unmount(b);
}

#[test]
fn a_file_with_pending_changes_on_the_second_mac_keeps_them_and_they_merge_when_it_commits() {
    let world = World::new();
    let (first, second, third) = (Mac::with(eager()), Mac::new(), Mac::new());
    let (a, _) = world.mount(&first, first.options());
    let (b, _) = world.mount(&second, second.options());
    serving(&a);
    serving(&b);
    second
        .mounts
        .save(&second.mountpoint(), "notes.md", b"the second Mac's")
        .unwrap();

    first
        .mounts
        .save(&first.mountpoint(), "notes.md", b"the first Mac's")
        .unwrap();
    first
        .mounts
        .save(&first.mountpoint(), "todo.txt", b"the first Mac's todo")
        .unwrap();
    eventually("the first Mac's other file shows on the second", || {
        read(&second, "todo.txt").is_some()
    });
    assert_eq!(
        read(&second, "notes.md").as_deref(),
        Some(&b"the second Mac's"[..])
    );
    assert!(b.status().pending, "the second Mac's save is still Pending");

    unmount(a);
    unmount(b);
    let (c, _) = world.mount(&third, third.options());
    serving(&c);
    assert_eq!(
        read(&third, "notes.md").as_deref(),
        Some(&b"the second Mac's"[..])
    );
    assert_eq!(
        read(&third, "todo.txt").as_deref(),
        Some(&b"the first Mac's todo"[..])
    );
    unmount(c);
}

#[test]
fn a_mount_that_lost_live_sync_shows_the_latest_head_once_it_reconnects() {
    let world = World::new();
    let (first, second) = (Mac::with(eager()), Mac::new());
    let (a, _) = world.mount(&first, first.options());
    let (b, _) = world.mount(&second, second.options());
    serving(&a);
    serving(&b);

    world.directory.cut_live_sync();
    first
        .mounts
        .save(&first.mountpoint(), "late.txt", b"saved while cut off")
        .unwrap();
    eventually("the first Mac Commits", || world.head().is_some());
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(read(&second, "late.txt"), None, "nothing reached it");
    world.directory.restore_live_sync();

    eventually("the second Mac shows the latest Head", || {
        read(&second, "late.txt").as_deref() == Some(b"saved while cut off")
    });
    unmount(a);
    unmount(b);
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
/// server.
fn crash(world: &World, mac: &Mac) {
    std::fs::create_dir_all(mac.mountpoint()).unwrap();
    mac.mounts
        .leave_dead_mount(&mac.mountpoint(), &mount::drive_tag(&world.id()));
}

#[test]
fn a_restart_clears_the_dead_mount_and_mounts_the_drive_again() {
    let (world, mac) = (World::new(), Mac::new());
    crash(&world, &mac);

    let (handle, events) = world.mount(
        &mac,
        MountOptions {
            clear_dead_mount: true,
            ..mac.options()
        },
    );
    serving(&handle);

    assert_eq!(handle.status().state, MountState::Mounted);
    assert!(matches!(
        events.all().first(),
        Some(MountEvent::DeadMountCleared { .. })
    ));
    mac.mounts
        .save(&mac.mountpoint(), "a.txt", b"hello")
        .unwrap();
    unmount(handle);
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
    crash(&world, &mac);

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
