//! Keeping several Drives mounted at once, by Drive ID, as an app does, through
//! `slashfs-client`'s public API. It runs against the fake mount adapter, the in-memory
//! Relayer and an in-RAM 0G, so nothing mounts for real.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slashfs_client::drives::{self, DriveDirectory, NamedDrive};
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{
    AlreadyMounted, MountEnv, MountOptions, MountPhase, MountReport, MountState, Mounts,
    ReadOnlyReason, Timings,
};
use slashfs_client::testing::{FakeDirectory, FakeMemoryPressure, FakeMounts, MemorySecrets};
use slashfs_core::CommitConfig;
use slashfs_core::lease::LeaseConfig;
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::ReaderConfig;

/// Mount timings fast enough for tests. Commits start 50 ms after the last change.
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
            idle: Duration::from_millis(50),
            retry: Duration::from_millis(10),
            max_retry: Duration::from_millis(10),
            ..CommitConfig::default()
        },
    }
}

/// One Mac with one account's Drives, on one Relayer and one 0G.
struct Mac {
    mounts: Mounts<Arc<FakeMounts>>,
    table: Arc<FakeMounts>,
    directory: Arc<FakeDirectory>,
    keys: MasterKeys,
    net: Arc<FakeStorage>,
    home: tempfile::TempDir,
    _sockets: tempfile::TempDir,
}

impl Mac {
    fn new() -> Self {
        let table = Arc::new(FakeMounts::default());
        let sockets = tempfile::tempdir().unwrap();
        let env = Arc::new(MountEnv {
            adapter: Arc::clone(&table),
            status_dir: sockets.path().join("slashfs"),
            memory: Arc::new(FakeMemoryPressure::default()),
            reader: ReaderConfig::default(),
            timings: quick(),
        });
        Self {
            mounts: Mounts::new(env),
            table,
            directory: Arc::new(FakeDirectory::default()),
            keys: Arc::new(MemorySecrets::default()).master_keys(),
            net: Arc::new(FakeStorage::default()),
            home: tempfile::tempdir().unwrap(),
            _sockets: sockets,
        }
    }

    fn make(&self, name: &str) -> NamedDrive {
        drives::init(self.directory.as_ref(), &self.keys, name)
            .unwrap()
            .drive
    }

    fn mountpoint(&self, drive: &NamedDrive) -> PathBuf {
        self.home.path().join("slashfs").join(&drive.name)
    }

    fn mount(&self, drive: &NamedDrive) -> anyhow::Result<()> {
        self.mounts.mount(
            Arc::clone(&self.net),
            Arc::clone(&self.directory) as Arc<dyn DriveDirectory>,
            drive.clone(),
            MountOptions::new(self.mountpoint(drive)),
        )
    }

    fn report(&self, drive: &NamedDrive) -> Option<MountReport> {
        self.mounts
            .reports()
            .into_iter()
            .find(|r| r.drive_id == drive.drive.id)
    }

    fn phase(&self, drive: &NamedDrive) -> Option<MountPhase> {
        self.report(drive).map(|r| r.phase)
    }

    fn head(&self, drive: &NamedDrive) -> Option<slashfs_core::Head> {
        self.directory
            .drives()
            .into_iter()
            .find(|d| d.drive_id == drive.drive.id)
            .and_then(|d| d.head)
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

#[test]
fn several_drives_mount_at_once_and_unmount_one_at_a_time() {
    let mac = Mac::new();
    let (work, photos) = (mac.make("Work"), mac.make("Photos"));

    mac.mount(&work).unwrap();
    mac.mount(&photos).unwrap();
    eventually("both Drives are mounted", || {
        mac.phase(&work) == Some(MountPhase::Serving)
            && mac.phase(&photos) == Some(MountPhase::Serving)
    });
    let report = mac.report(&work).unwrap();
    assert_eq!(report.mountpoint, mac.mountpoint(&work));
    assert_eq!(report.status.state, MountState::Writable);
    assert_eq!(report.failure, None);

    mac.mounts.unmount(&work.drive.id, false).unwrap();
    eventually("Work's mount is over", || {
        mac.phase(&work) == Some(MountPhase::Done)
    });

    assert_eq!(mac.report(&work).unwrap().failure, None);
    assert_eq!(mac.phase(&photos), Some(MountPhase::Serving));
    assert_eq!(mac.table.read_only(&mac.mountpoint(&work)), None);
    mac.mounts.unmount_all(false);
}

#[test]
fn a_drive_another_mac_writes_to_reports_read_only() {
    let mac = Mac::new();
    let work = mac.make("Work");
    mac.directory.lease_to_another_device(&work.drive.id);

    mac.mount(&work).unwrap();
    eventually("Work is mounted", || {
        mac.phase(&work) == Some(MountPhase::Serving)
    });

    assert_eq!(
        mac.report(&work).unwrap().status.state,
        MountState::ReadOnly(ReadOnlyReason::HeldElsewhere)
    );
    mac.mounts.unmount_all(false);
}

#[test]
fn a_drive_still_mounted_here_is_not_mounted_again() {
    let mac = Mac::new();
    let work = mac.make("Work");
    mac.mount(&work).unwrap();

    let again = mac.mount(&work).unwrap_err();

    assert!(
        again.downcast_ref::<AlreadyMounted>().is_some(),
        "{again:#}"
    );
    mac.mounts.unmount_all(false);
}

#[test]
fn a_drive_unmounted_here_can_be_mounted_again() {
    let mac = Mac::new();
    let work = mac.make("Work");
    mac.mount(&work).unwrap();
    mac.mounts.unmount_all(false);

    mac.mount(&work).unwrap();
    eventually("Work is mounted again", || {
        mac.phase(&work) == Some(MountPhase::Serving)
    });

    mac.mounts.unmount_all(false);
}

#[test]
fn a_mount_that_fails_says_why() {
    let mac = Mac::new();
    let work = mac.make("Work");
    let mountpoint = mac.mountpoint(&work);
    std::fs::create_dir_all(&mountpoint).unwrap();
    std::fs::write(mountpoint.join("notes.txt"), b"mine").unwrap();

    mac.mount(&work).unwrap();
    eventually("the mount is over", || {
        mac.phase(&work) == Some(MountPhase::Done)
    });

    let failure = mac.report(&work).unwrap().failure.expect("a failure");
    assert!(failure.contains("is not empty"), "{failure}");
}

#[test]
fn a_drive_ejected_in_finder_ends_with_no_failure() {
    let mac = Mac::new();
    let work = mac.make("Work");
    mac.mount(&work).unwrap();
    eventually("Work is mounted", || {
        mac.phase(&work) == Some(MountPhase::Serving)
    });

    mac.table.eject(&mac.mountpoint(&work));
    eventually("the mount is over", || {
        mac.phase(&work) == Some(MountPhase::Done)
    });

    assert_eq!(mac.report(&work).unwrap().failure, None);
}

#[test]
fn unmounting_every_drive_waits_until_what_was_saved_on_each_is_uploaded() {
    let mac = Mac::new();
    let (work, photos) = (mac.make("Work"), mac.make("Photos"));
    for drive in [&work, &photos] {
        mac.mount(drive).unwrap();
        eventually("the Drive is mounted", || {
            mac.phase(drive) == Some(MountPhase::Serving)
        });
        mac.table
            .save(&mac.mountpoint(drive), "a.txt", b"hello")
            .unwrap();
    }

    mac.mounts.unmount_all(false);

    for drive in [&work, &photos] {
        assert!(mac.head(drive).is_some(), "{} was uploaded", drive.name);
        let report = mac.report(drive).unwrap();
        assert_eq!(report.phase, MountPhase::Done);
        assert!(!report.status.busy());
        assert_eq!(mac.table.read_only(&mac.mountpoint(drive)), None);
    }
}

#[test]
fn the_watch_hears_a_save_and_then_its_upload() {
    let mac = Mac::new();
    let work = mac.make("Work");
    let heard = Arc::new(Mutex::new(Vec::<Vec<MountReport>>::new()));
    let watch = mac
        .mounts
        .watch(Duration::from_millis(1), {
            let heard = Arc::clone(&heard);
            move |reports| heard.lock().unwrap().push(reports)
        })
        .unwrap();
    eventually("the watch starts", || !heard.lock().unwrap().is_empty());
    mac.mount(&work).unwrap();
    eventually("Work is mounted", || {
        mac.phase(&work) == Some(MountPhase::Serving)
    });

    mac.table
        .save(&mac.mountpoint(&work), "a.txt", b"hello")
        .unwrap();
    eventually("the save is uploaded", || mac.head(&work).is_some());
    eventually("the watch hears the upload", || {
        heard.lock().unwrap().last().is_some_and(|reports| {
            reports
                .iter()
                .any(|r| r.status.last_commit.is_some() && !r.status.busy())
        })
    });
    drop(watch);

    let heard = heard.lock().unwrap();
    assert!(heard[0].is_empty(), "the watch starts with nothing mounted");
    assert!(
        heard.iter().flatten().any(|r| r.status.pending_bytes == 5),
        "the watch heard the save before it was uploaded"
    );
    assert!(
        heard.windows(2).all(|pair| pair[0] != pair[1]),
        "the watch only speaks when something changed"
    );
    drop(heard);
    mac.mounts.unmount_all(false);
}
