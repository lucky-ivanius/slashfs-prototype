//! Tests for one Drive on two Macs (issue #12, SPEC §5.6). Each Mac mounts the Drive
//! through its own view and Committer, against one in-RAM fake 0G and a fake Coordinator that
//! keeps the Head and the Writer Lease the way the Drive's Durable Object does.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slashfs_core::lease::{
    self, LeaseClaim, LeaseConfig, LeaseEvent, LeaseHolder, LeaseKeeper, LeaseStatus, LeaseStore,
};
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::{DriveView, ROOT, ReaderConfig};
use slashfs_core::{CommitConfig, Committer, Drive, Error, Head, HeadStore, Result};

/// The Drive's Durable Object: its Head, and its Writer Lease.
struct Coordinator {
    /// How long a lease lasts without renewal. SPEC's is 2 minutes.
    ttl: Duration,
    state: Mutex<CoordinatorState>,
    /// While set, moving the Head fails as if the Coordinator could not be reached.
    heads_unreachable: AtomicBool,
}

#[derive(Default)]
struct CoordinatorState {
    head: Option<Head>,
    lease: Option<Lease>,
}

struct Lease {
    holder: LeaseHolder,
    expires: Instant,
    take_over: Option<(LeaseHolder, Instant)>,
}

impl Coordinator {
    fn new(ttl: Duration) -> Arc<Self> {
        Arc::new(Self {
            ttl,
            state: Mutex::default(),
            heads_unreachable: AtomicBool::new(false),
        })
    }

    fn head(&self) -> Option<Head> {
        self.state.lock().unwrap().head
    }

    /// When the current Writer Lease runs out unless it is renewed.
    fn lease_expires(&self) -> Option<Instant> {
        self.state.lock().unwrap().lease.as_ref().map(|l| l.expires)
    }

    fn claim(&self, holder: LeaseHolder, take_over: bool) -> LeaseClaim {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        let head = state.head;
        let lease = state.lease.take();
        match lease {
            Some(lease) if lease.holder != holder && lease.expires > now => {
                let expires_in = lease.expires - now;
                let take_over = if take_over {
                    Some((holder, now + self.ttl))
                } else {
                    lease.take_over
                };
                let asked = take_over.is_some_and(|(by, _)| by == holder);
                state.lease = Some(Lease { take_over, ..lease });
                let status = if asked {
                    LeaseStatus::Waiting { expires_in }
                } else {
                    LeaseStatus::Elsewhere { expires_in }
                };
                LeaseClaim { status, head }
            }
            lease => {
                let request = lease
                    .filter(|l| l.holder == holder)
                    .and_then(|l| l.take_over)
                    .filter(|&(_, lapses)| lapses > now);
                state.lease = Some(Lease {
                    holder,
                    expires: now + self.ttl,
                    take_over: request,
                });
                LeaseClaim {
                    status: LeaseStatus::Held {
                        hand_over: request.is_some(),
                    },
                    head,
                }
            }
        }
    }

    fn release(&self, holder: LeaseHolder) {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        let Some(lease) = state.lease.take_if(|l| l.holder == holder) else {
            return;
        };
        if let Some((by, lapses)) = lease.take_over
            && lapses > now
        {
            state.lease = Some(Lease {
                holder: by,
                expires: now + self.ttl,
                take_over: None,
            });
        }
    }

    fn move_head(&self, holder: LeaseHolder, expected: Option<Head>, head: Head) -> Result<()> {
        if self.heads_unreachable.load(Ordering::SeqCst) {
            return Err(Error::Storage("the Coordinator is unreachable".to_string()));
        }
        let mut state = self.state.lock().unwrap();
        if state.lease.as_ref().is_none_or(|l| l.holder != holder) {
            return Err(Error::LeaseLost);
        }
        if state.head != expected {
            return Err(Error::HeadMoved {
                current: state.head,
            });
        }
        state.head = Some(head);
        Ok(())
    }
}

/// The Coordinator as one Mac's mount talks to it.
struct Device {
    coordinator: Arc<Coordinator>,
    holder: LeaseHolder,
}

impl HeadStore for Device {
    fn move_head(&self, _drive_id: &[u8; 32], expected: Option<Head>, head: Head) -> Result<()> {
        self.coordinator.move_head(self.holder, expected, head)
    }
}

impl LeaseStore for Device {
    fn claim(&self, take_over: bool) -> Result<LeaseClaim> {
        Ok(self.coordinator.claim(self.holder, take_over))
    }

    fn release(&self) -> Result<()> {
        self.coordinator.release(self.holder);
        Ok(())
    }
}

/// How often the tests' mounts renew, and poll while waiting for a take-over.
const RENEW: Duration = Duration::from_millis(40);

fn lease_config() -> LeaseConfig {
    LeaseConfig {
        renew_every: RENEW,
        poll: RENEW,
    }
}

/// One Mac with the Drive mounted.
struct Mac {
    view: Arc<DriveView<FakeStorage>>,
    committer: Committer<FakeStorage>,
    keeper: Option<LeaseKeeper>,
    events: Arc<Mutex<Vec<LeaseEvent>>>,
}

/// Mounts `drive` on a new Mac, as `slashfs mount` does: claims the Writer Lease (asking
/// for a take-over if `take_over`), then mounts read-write if it got it, and read-only at
/// the Head the claim saw if not.
fn mount(
    store: &Arc<FakeStorage>,
    coordinator: &Arc<Coordinator>,
    drive: &Drive,
    take_over: bool,
) -> Mac {
    let device = Arc::new(Device {
        coordinator: Arc::clone(coordinator),
        holder: LeaseHolder::generate(),
    });
    let claim = lease::acquire(device.as_ref(), take_over, &lease_config(), |_| {}).unwrap();
    let view = Arc::new(DriveView::new(
        Arc::clone(store),
        drive,
        claim.head,
        ReaderConfig::default(),
    ));
    let writable = matches!(claim.status, LeaseStatus::Held { .. });
    if !writable {
        view.set_read_only();
    }
    let committer = Committer::start(
        Arc::clone(&view),
        Arc::clone(&device) as Arc<dyn HeadStore>,
        CommitConfig {
            idle: Duration::from_millis(30),
            retry: Duration::from_millis(30),
            ..CommitConfig::default()
        },
    )
    .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let keeper = writable.then(|| {
        let events = Arc::clone(&events);
        LeaseKeeper::start(
            Arc::clone(&view),
            device as Arc<dyn LeaseStore>,
            lease_config(),
            move |event| events.lock().unwrap().push(event),
        )
        .unwrap()
    });
    Mac {
        view,
        committer,
        keeper,
        events,
    }
}

impl Mac {
    fn save(&self, name: &str, content: &[u8]) -> Result<()> {
        let id = self.view.create_file(ROOT, name, false)?.id;
        self.view.set_attr(id, Some(0), None)?;
        self.view.write(id, 0, content)?;
        Ok(())
    }

    fn read(&self, name: &str) -> Vec<u8> {
        let id = self.view.lookup(ROOT, name).unwrap();
        self.view.read(id, 0, 1 << 20).unwrap().0
    }

    fn events(&self) -> Vec<LeaseEvent> {
        self.events.lock().unwrap().clone()
    }

    /// Unmounts as `slashfs unmount` does: Commits what is Pending, then lets go of the
    /// lease.
    fn unmount(self) {
        assert!(self.view.wait_until_committed(Duration::from_secs(10)));
        self.committer.stop();
        if let Some(keeper) = self.keeper {
            keeper.release().unwrap();
        }
    }

    /// Stops dead, as a crash or a power cut does: nothing is Committed or released.
    fn crash(self) {
        drop(self.keeper);
        drop(self.committer);
    }
}

fn eventually(within: Duration, cond: impl Fn() -> bool) -> bool {
    let give_up = Instant::now() + within;
    while Instant::now() < give_up {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    cond()
}

fn drive() -> (Arc<FakeStorage>, Arc<Coordinator>, Drive) {
    (
        Arc::new(FakeStorage::new()),
        Coordinator::new(Duration::from_secs(120)),
        Drive::generate(),
    )
}

#[test]
fn files_saved_on_one_mac_are_there_when_another_mounts_the_drive() {
    let (store, coordinator, drive) = drive();
    let a = mount(&store, &coordinator, &drive, false);
    a.save("report.txt", b"written on Mac A").unwrap();
    a.unmount();

    let b = mount(&store, &coordinator, &drive, false);

    assert!(!b.view.is_read_only());
    assert_eq!(b.read("report.txt"), b"written on Mac A");
}

#[test]
fn while_one_mac_holds_the_lease_another_mounts_read_only_and_its_writes_fail() {
    let (store, coordinator, drive) = drive();
    let a = mount(&store, &coordinator, &drive, false);
    a.save("a.txt", b"from A").unwrap();
    assert!(a.view.wait_until_committed(Duration::from_secs(10)));

    let b = mount(&store, &coordinator, &drive, false);

    assert!(b.view.is_read_only());
    assert!(b.view.status().read_only);
    assert_eq!(b.read("a.txt"), b"from A");
    let file = b.view.lookup(ROOT, "a.txt").unwrap();
    for refused in [
        b.view.write(file, 0, b"x").map(drop),
        b.view.set_attr(file, Some(0), None).map(drop),
        b.view.create_file(ROOT, "new.txt", false).map(drop),
        b.view.create_file(ROOT, "a.txt", false).map(drop),
        b.view.mkdir(ROOT, "dir").map(drop),
        b.view.rename(ROOT, "a.txt", ROOT, "b.txt"),
        b.view.remove(ROOT, "a.txt"),
    ] {
        assert!(matches!(refused, Err(Error::ReadOnly)), "{refused:?}");
    }
    assert!(!b.view.status().pending);
    // A keeps writing, as the only writer.
    a.save("a.txt", b"still A").unwrap();
    assert!(a.view.wait_until_committed(Duration::from_secs(10)));
    assert!(!a.view.is_read_only());
}

#[test]
fn a_mount_in_a_drive_nobody_holds_writes_once_the_holder_unmounts() {
    let (store, coordinator, drive) = drive();
    let a = mount(&store, &coordinator, &drive, false);
    a.save("a.txt", b"one").unwrap();
    a.unmount();

    let b = mount(&store, &coordinator, &drive, false);
    b.save("b.txt", b"two").unwrap();

    assert!(b.view.wait_until_committed(Duration::from_secs(10)));
    assert_eq!(coordinator.head(), b.view.head());
}

#[test]
fn a_take_over_commits_what_the_old_holder_had_pending_before_the_new_one_writes() {
    let (store, coordinator, drive) = drive();
    // A's changes wait for a minute of quiet, so they are still Pending when B asks.
    let a = {
        let device = Arc::new(Device {
            coordinator: Arc::clone(&coordinator),
            holder: LeaseHolder::generate(),
        });
        assert!(matches!(
            device.claim(false).unwrap().status,
            LeaseStatus::Held { .. }
        ));
        let view = Arc::new(DriveView::new(
            Arc::clone(&store),
            &drive,
            None,
            ReaderConfig::default(),
        ));
        let committer = Committer::start(
            Arc::clone(&view),
            Arc::clone(&device) as Arc<dyn HeadStore>,
            CommitConfig {
                idle: Duration::from_secs(60),
                ..CommitConfig::default()
            },
        )
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let keeper = {
            let events = Arc::clone(&events);
            LeaseKeeper::start(
                Arc::clone(&view),
                device as Arc<dyn LeaseStore>,
                lease_config(),
                move |event| events.lock().unwrap().push(event),
            )
            .unwrap()
        };
        Mac {
            view,
            committer,
            keeper: Some(keeper),
            events,
        }
    };
    a.save("draft.txt", b"saved on A, not yet Committed")
        .unwrap();
    assert!(a.view.status().pending);

    let b = mount(&store, &coordinator, &drive, true);

    assert!(!b.view.is_read_only());
    assert_eq!(b.read("draft.txt"), b"saved on A, not yet Committed");
    assert!(a.view.is_read_only());
    assert!(!a.view.status().pending);
    assert!(matches!(a.save("late.txt", b"x"), Err(Error::ReadOnly)));
    assert!(eventually(Duration::from_secs(5), || a
        .events()
        .contains(&LeaseEvent::HandedOver)));
    assert_eq!(a.events()[0], LeaseEvent::HandingOver);
    b.save("draft.txt", b"edited on B").unwrap();
    assert!(b.view.wait_until_committed(Duration::from_secs(10)));
    assert_eq!(coordinator.head(), b.view.head());
    a.unmount();
}

#[test]
fn a_take_over_of_a_drive_nobody_holds_gets_the_lease_at_once() {
    let (store, coordinator, drive) = drive();

    let b = mount(&store, &coordinator, &drive, true);

    assert!(!b.view.is_read_only());
}

#[test]
fn if_the_holder_crashes_another_mac_can_write_once_its_lease_expires() {
    let (store, _, drive) = drive();
    let coordinator = Coordinator::new(Duration::from_millis(400));
    let a = mount(&store, &coordinator, &drive, false);
    a.save("a.txt", b"committed before the crash").unwrap();
    assert!(a.view.wait_until_committed(Duration::from_secs(10)));
    a.crash();
    // Timed from A's last renewal, not from the crash, so a renewal that ran late on a busy
    // machine doesn't shorten the wait.
    let expires = coordinator.lease_expires().unwrap();
    assert!(expires > Instant::now());

    let b = mount(&store, &coordinator, &drive, true);

    assert!(Instant::now() >= expires);
    assert!(!b.view.is_read_only());
    assert_eq!(b.read("a.txt"), b"committed before the crash");
    b.save("b.txt", b"written after").unwrap();
    assert!(b.view.wait_until_committed(Duration::from_secs(10)));
}

#[test]
fn a_holder_that_renews_keeps_its_lease_past_the_expiry() {
    let (store, _, drive) = drive();
    let coordinator = Coordinator::new(Duration::from_millis(400));
    let a = mount(&store, &coordinator, &drive, false);

    std::thread::sleep(Duration::from_secs(1));
    let b = mount(&store, &coordinator, &drive, false);

    assert!(b.view.is_read_only());
    a.save("a.txt", b"still writing").unwrap();
    assert!(a.view.wait_until_committed(Duration::from_secs(10)));
}

#[test]
fn a_holder_that_lost_its_lease_turns_read_only_and_stops_committing() {
    let (store, _, drive) = drive();
    let coordinator = Coordinator::new(Duration::from_millis(400));
    let mut a = mount(&store, &coordinator, &drive, false);
    // A stops renewing, as a Mac that went offline does, and B takes the Drive.
    drop(a.keeper.take());
    std::thread::sleep(Duration::from_millis(450));
    let b = mount(&store, &coordinator, &drive, false);
    assert!(!b.view.is_read_only());
    b.save("b.txt", b"B's").unwrap();
    assert!(b.view.wait_until_committed(Duration::from_secs(10)));

    // Back online, A's next Commit finds it no longer holds the lease.
    a.save("a.txt", b"A's").unwrap();

    assert!(eventually(Duration::from_secs(5), || a
        .view
        .status()
        .blocked));
    let status = a.view.status();
    assert!(status.pending);
    assert!(status.last_error.unwrap().contains("Writer Lease"));
    assert_eq!(coordinator.head(), b.view.head());
    assert!(a.events().is_empty());
}

#[test]
fn a_keeper_that_finds_another_mac_holds_the_lease_turns_its_mount_read_only() {
    let (store, _, drive) = drive();
    let coordinator = Coordinator::new(Duration::from_millis(400));
    let device = Arc::new(Device {
        coordinator: Arc::clone(&coordinator),
        holder: LeaseHolder::generate(),
    });
    device.claim(false).unwrap();
    let view = Arc::new(DriveView::new(
        Arc::clone(&store),
        &drive,
        None,
        ReaderConfig::default(),
    ));
    // Another Mac takes the lease once A's has expired, before A's keeper renews it.
    std::thread::sleep(Duration::from_millis(450));
    let b = mount(&store, &coordinator, &drive, false);
    let events = Arc::new(Mutex::new(Vec::new()));

    let keeper = {
        let events = Arc::clone(&events);
        LeaseKeeper::start(
            Arc::clone(&view),
            device as Arc<dyn LeaseStore>,
            lease_config(),
            move |event| events.lock().unwrap().push(event),
        )
        .unwrap()
    };

    assert!(eventually(Duration::from_secs(5), || view.is_read_only()));
    assert_eq!(*events.lock().unwrap(), [LeaseEvent::Lost]);
    assert!(view.status().blocked);
    keeper.release().unwrap();
    assert!(!b.view.is_read_only());
}

#[test]
fn unmounting_lets_go_of_the_lease_so_another_mac_writes_at_once() {
    let (store, coordinator, drive) = drive();
    let a = mount(&store, &coordinator, &drive, false);
    a.unmount();

    let started = Instant::now();
    let b = mount(&store, &coordinator, &drive, true);

    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(!b.view.is_read_only());
}

#[test]
fn quitting_during_a_hand_over_does_not_wait_out_a_renewal_for_commits_that_cannot_land() {
    let (store, coordinator, drive) = drive();
    let device = Arc::new(Device {
        coordinator: Arc::clone(&coordinator),
        holder: LeaseHolder::generate(),
    });
    device.claim(false).unwrap();
    let view = Arc::new(DriveView::new(
        Arc::clone(&store),
        &drive,
        None,
        ReaderConfig::default(),
    ));
    let _committer = Committer::start(
        Arc::clone(&view),
        Arc::clone(&device) as Arc<dyn HeadStore>,
        CommitConfig {
            idle: Duration::from_secs(60),
            retry: Duration::from_millis(30),
            ..CommitConfig::default()
        },
    )
    .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let keeper = {
        let events = Arc::clone(&events);
        LeaseKeeper::start(
            Arc::clone(&view),
            Arc::clone(&device) as Arc<dyn LeaseStore>,
            LeaseConfig {
                renew_every: Duration::from_secs(2),
                ..lease_config()
            },
            move |event| events.lock().unwrap().push(event),
        )
        .unwrap()
    };
    let id = view.create_file(ROOT, "stuck.txt", false).unwrap().id;
    view.write(id, 0, b"can't reach the Coordinator").unwrap();
    coordinator.heads_unreachable.store(true, Ordering::SeqCst);
    let other = LeaseHolder::generate();
    coordinator.claim(other, true);
    assert!(eventually(Duration::from_secs(5), || events
        .lock()
        .unwrap()
        .contains(&LeaseEvent::HandingOver)));

    let started = Instant::now();
    keeper.release().unwrap();

    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert!(view.status().pending);
}

/// A Mac's Coordinator connection that drops the next few lease claims, as a flaky network does.
struct Flaky {
    device: Device,
    dropped: Mutex<usize>,
}

impl LeaseStore for Flaky {
    fn claim(&self, take_over: bool) -> Result<LeaseClaim> {
        let mut dropped = self.dropped.lock().unwrap();
        if *dropped > 0 {
            *dropped -= 1;
            return Err(Error::Storage("the connection dropped".to_string()));
        }
        drop(dropped);
        self.device.claim(take_over)
    }

    fn release(&self) -> Result<()> {
        self.device.release()
    }
}

#[test]
fn a_take_over_keeps_waiting_through_a_few_failed_calls() {
    let (store, coordinator, drive) = drive();
    let _a = mount(&store, &coordinator, &drive, false);
    let b = Flaky {
        device: Device {
            coordinator: Arc::clone(&coordinator),
            holder: LeaseHolder::generate(),
        },
        dropped: Mutex::new(0),
    };
    let mut asked = false;

    let claim = lease::acquire(&b, true, &lease_config(), |_| {
        // The holder has seen the request; now the network drops a few polls.
        asked = true;
        *b.dropped.lock().unwrap() = 2;
    })
    .unwrap();

    assert!(asked);
    assert!(matches!(claim.status, LeaseStatus::Held { .. }));
}

#[test]
fn a_cancelled_take_over_stops_waiting_and_leaves_the_lease_with_its_holder() {
    let (_, coordinator, _) = drive();
    // A Mac that holds the lease and never renews, so it never hands over.
    let a = Device {
        coordinator: Arc::clone(&coordinator),
        holder: LeaseHolder::generate(),
    };
    a.claim(false).unwrap();
    let b = Device {
        coordinator: Arc::clone(&coordinator),
        holder: LeaseHolder::generate(),
    };
    let asked = AtomicBool::new(false);

    let claim = lease::acquire_unless(
        &b,
        true,
        &lease_config(),
        |_| asked.store(true, Ordering::SeqCst),
        || asked.load(Ordering::SeqCst),
    )
    .unwrap();

    assert_eq!(claim, None);
    assert!(matches!(
        a.claim(false).unwrap().status,
        LeaseStatus::Held { .. }
    ));
}

#[test]
fn a_mount_that_cannot_reach_the_coordinator_at_all_says_so_at_once() {
    let (_, coordinator, _) = drive();
    let b = Flaky {
        device: Device {
            coordinator,
            holder: LeaseHolder::generate(),
        },
        dropped: Mutex::new(1),
    };

    let result = lease::acquire(&b, true, &lease_config(), |_| {});

    assert!(result.is_err());
}
