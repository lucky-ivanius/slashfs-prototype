//! Keeping several Drives mounted at once, by Drive ID, as an app does, through
//! `slashfs-client`'s public API. It runs against the fake mount adapter, the in-memory
//! Coordinator and an in-RAM 0G, so nothing mounts for real.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slashfs_client::drives::{self, DriveDirectory, NamedDrive};
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{
    AlreadyMounted, MountEnv, MountOptions, MountPhase, MountReport, MountState, Mounts,
    NotReadOnly, ReadOnlyReason, TakeOverState, Timings,
};
use slashfs_client::records::{RecordStore, take_lost_pending};
use slashfs_client::testing::{
    FakeDirectory, FakeMemoryPressure, FakeMounts, MemoryRecords, MemorySecrets,
};
use slashfs_core::CommitConfig;
use slashfs_core::lease::LeaseConfig;
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::storage::{Storage, TxSeq};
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

/// The in-RAM 0G, which can be cut off.
#[derive(Default)]
struct Net {
    store: FakeStorage,
    down: AtomicBool,
}

impl Net {
    /// Cuts 0G off: every Commit fails from now on, so what is Pending stays Pending.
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

/// One Mac with one account's Drives, on one Coordinator and one 0G.
struct Mac {
    mounts: Mounts<Arc<FakeMounts>>,
    table: Arc<FakeMounts>,
    directory: Arc<FakeDirectory>,
    keys: MasterKeys,
    net: Arc<Net>,
    home: tempfile::TempDir,
    _sockets: tempfile::TempDir,
}

impl Mac {
    fn new() -> Self {
        Self::on(
            Arc::new(FakeDirectory::default()),
            Arc::new(MemorySecrets::default()).master_keys(),
            Arc::new(Net::default()),
        )
    }

    /// Another Mac signed in to the same account, with the same Master Key.
    fn another(&self) -> Self {
        Self::on(
            Arc::clone(&self.directory),
            self.keys.clone(),
            Arc::clone(&self.net),
        )
    }

    fn on(directory: Arc<FakeDirectory>, keys: MasterKeys, net: Arc<Net>) -> Self {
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
            directory,
            keys,
            net,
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
        self.mount_with(drive, MountOptions::new(self.mountpoint(drive)))
    }

    fn mount_with(&self, drive: &NamedDrive, options: MountOptions) -> anyhow::Result<()> {
        self.mounts.mount(
            Arc::clone(&self.net),
            Arc::clone(&self.directory) as Arc<dyn DriveDirectory>,
            drive.clone(),
            options,
        )
    }

    fn take_over(&self, drive: &NamedDrive) -> anyhow::Result<()> {
        self.mounts.take_over(
            Arc::clone(&self.net),
            Arc::clone(&self.directory) as Arc<dyn DriveDirectory>,
            drive.clone(),
            MountOptions::new(self.mountpoint(drive)),
        )
    }

    fn state(&self, drive: &NamedDrive) -> Option<MountState> {
        self.report(drive)
            .filter(|r| r.phase == MountPhase::Serving)
            .map(|r| r.status.state)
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
fn discarding_ends_unmounting_every_drive_without_uploading_what_was_left() {
    let mac = Mac::new();
    let work = mac.make("Work");
    mac.mount(&work).unwrap();
    eventually("the Drive is mounted", || {
        mac.phase(&work) == Some(MountPhase::Serving)
    });
    mac.net.go_down();
    mac.table
        .save(&mac.mountpoint(&work), "a.txt", b"hello")
        .unwrap();

    std::thread::scope(|s| {
        let unmounting = s.spawn(|| mac.mounts.unmount_all(false));
        eventually("the Drive waits to upload what was saved", || {
            mac.report(&work)
                .is_some_and(|r| r.phase == MountPhase::Quitting && r.status.pending_bytes == 5)
        });

        mac.mounts.discard_all();

        unmounting.join().unwrap();
    });
    let report = mac.report(&work).unwrap();
    assert_eq!(report.phase, MountPhase::Done);
    assert!(
        report
            .failure
            .as_deref()
            .is_some_and(|f| f.contains("discarded")),
        "{:?}",
        report.failure
    );
    assert_eq!(mac.head(&work), None, "nothing was uploaded");
    assert_eq!(mac.directory.lease_holder(&work.drive.id), None);
}

#[test]
fn a_deadline_ends_unmounting_every_drive_and_keeps_the_lost_pending_record() {
    let mac = Mac::new();
    let work = mac.make("Work");
    let records = Arc::new(MemoryRecords::default());
    mac.mount_with(
        &work,
        MountOptions {
            records: Some(Arc::clone(&records) as Arc<dyn RecordStore>),
            ..MountOptions::new(mac.mountpoint(&work))
        },
    )
    .unwrap();
    eventually("the Drive is mounted", || {
        mac.phase(&work) == Some(MountPhase::Serving)
    });
    mac.net.go_down();
    mac.table
        .save(&mac.mountpoint(&work), "a.txt", b"hello")
        .unwrap();

    std::thread::scope(|s| {
        let unmounting = s.spawn(|| mac.mounts.unmount_all(true));
        eventually("the Drive waits to upload what was saved", || {
            mac.report(&work)
                .is_some_and(|r| r.phase == MountPhase::Quitting && r.status.pending_bytes == 5)
        });

        mac.mounts.quit_all_by(Instant::now());

        unmounting.join().unwrap();
    });
    let report = mac.report(&work).unwrap();
    assert!(
        report
            .failure
            .as_deref()
            .is_some_and(|f| f.contains("no time left")),
        "{:?}",
        report.failure
    );
    assert_eq!(mac.head(&work), None, "nothing was uploaded");
    assert_eq!(
        take_lost_pending(records.as_ref(), &work.drive.id).unwrap(),
        Some(5),
        "the next start can tell what was lost"
    );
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

#[test]
fn making_a_read_only_drive_writable_waits_for_the_other_mac_to_upload_then_writes_from_its_head() {
    let writing = Mac::new();
    let taking = writing.another();
    let work = writing.make("Work");
    writing.mount(&work).unwrap();
    eventually("the first Mac writes", || {
        writing.state(&work) == Some(MountState::Writable)
    });
    taking.mount(&work).unwrap();
    eventually("the second Mac reads", || {
        taking.state(&work) == Some(MountState::ReadOnly(ReadOnlyReason::HeldElsewhere))
    });
    writing
        .table
        .save(&writing.mountpoint(&work), "a.txt", b"hello")
        .unwrap();

    taking.take_over(&work).unwrap();
    eventually("the second Mac writes", || {
        taking.state(&work) == Some(MountState::Writable)
    });

    // The first Mac uploaded what it had saved before it let go, and reads from now on.
    let handed = writing.report(&work).unwrap().status;
    assert_eq!(
        handed.state,
        MountState::ReadOnly(ReadOnlyReason::HeldElsewhere)
    );
    assert!(!handed.busy());
    assert!(handed.last_commit.is_some(), "a.txt was uploaded");
    assert_eq!(taking.report(&work).unwrap().take_over, None);
    // The second Mac starts from that Head: its own upload lands on top of it.
    let handed_head = taking.head(&work);
    taking
        .table
        .save(&taking.mountpoint(&work), "b.txt", b"mine")
        .unwrap();
    eventually("the second Mac's save is uploaded", || {
        taking.head(&work) != handed_head
            && taking
                .report(&work)
                .is_some_and(|r| r.status.last_commit.is_some() && !r.status.busy())
    });
    assert!(!taking.report(&work).unwrap().status.blocked);
    taking.mounts.unmount_all(false);
    writing.mounts.unmount_all(false);
}

#[test]
fn a_cancelled_take_over_leaves_the_drive_mounted_read_only() {
    let mac = Mac::new();
    let work = mac.make("Work");
    mac.directory.lease_to_another_device(&work.drive.id);
    let writer = mac.directory.lease_holder(&work.drive.id);
    mac.mount(&work).unwrap();
    eventually("Work is mounted", || {
        mac.state(&work) == Some(MountState::ReadOnly(ReadOnlyReason::HeldElsewhere))
    });

    mac.take_over(&work).unwrap();
    assert_eq!(
        mac.report(&work).unwrap().take_over,
        Some(TakeOverState::Waiting)
    );
    // The read-only mount keeps serving while the take-over waits.
    assert_eq!(mac.table.read_only(&mac.mountpoint(&work)), Some(true));
    let claims = mac.directory.lease_claims();
    eventually("the take-over asks again", || {
        mac.directory.lease_claims() > claims + 1
    });
    mac.mounts.cancel_take_over(&work.drive.id);

    assert_eq!(mac.report(&work).unwrap().take_over, None);
    // It stops asking within one poll (10 ms here).
    std::thread::sleep(Duration::from_millis(50));
    let claims = mac.directory.lease_claims();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(mac.directory.lease_claims(), claims);
    assert_eq!(
        mac.state(&work),
        Some(MountState::ReadOnly(ReadOnlyReason::HeldElsewhere))
    );
    assert_eq!(mac.directory.lease_holder(&work.drive.id), writer);
    mac.mounts.unmount_all(false);
}

#[test]
fn only_a_drive_mounted_read_only_can_be_made_writable() {
    let mac = Mac::new();
    let (work, photos) = (mac.make("Work"), mac.make("Photos"));
    mac.mount(&work).unwrap();
    eventually("Work is mounted", || {
        mac.state(&work) == Some(MountState::Writable)
    });

    for drive in [&work, &photos] {
        let refused = mac.take_over(drive).unwrap_err();
        assert!(
            refused.downcast_ref::<NotReadOnly>().is_some(),
            "{refused:#}"
        );
    }
    assert_eq!(mac.report(&work).unwrap().take_over, None);
    mac.mounts.unmount_all(false);
}

#[test]
fn unmounting_a_drive_stops_its_take_over_and_nothing_mounts_again() {
    let mac = Mac::new();
    let work = mac.make("Work");
    mac.directory.lease_to_another_device(&work.drive.id);
    let writer = mac.directory.lease_holder(&work.drive.id);
    mac.mount(&work).unwrap();
    eventually("Work is mounted", || mac.state(&work).is_some());
    mac.take_over(&work).unwrap();

    mac.mounts.unmount_all(false);

    // The take-over's thread is over too: it asks no more.
    let claims = mac.directory.lease_claims();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(mac.directory.lease_claims(), claims);
    let report = mac.report(&work).unwrap();
    assert_eq!(report.phase, MountPhase::Done);
    assert_eq!(report.take_over, None);
    assert_eq!(mac.table.read_only(&mac.mountpoint(&work)), None);
    assert_eq!(mac.directory.lease_holder(&work.drive.id), writer);
}
