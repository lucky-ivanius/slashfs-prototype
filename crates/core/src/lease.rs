//! The Writer Lease: one device at a time may Commit to a Drive (SPEC §5.6).
//!
//! The lease lives in the Drive's Durable Object on the Coordinator, reached through a
//! [`LeaseStore`]. A mount names itself with a random [`LeaseHolder`] and claims the lease
//! when it starts:
//!
//! - If nobody holds it, or the holder let it expire and nobody took it since, the mount
//!   gets it and mounts read-write. A [`LeaseKeeper`] then renews it every
//!   [`LeaseConfig::renew_every`] (30 s). The Coordinator lets a lease expire 2 minutes after
//!   its last renewal, so a crashed Mac does not lock the Drive forever.
//! - If another device holds it, the mount is read-only, as of the Head the claim saw.
//! - A take-over (`slashfs mount --take-over`) asks the holder to hand the lease over, and
//!   waits. The holder's keeper sees the request when it next renews: it turns the view
//!   read-only, Commits what is Pending, and only then releases the lease, which goes
//!   straight to the device that asked. If the holder has crashed, the lease expires and
//!   the waiting device gets it then. [`acquire`] does the claiming and the waiting.
//!
//! The Coordinator moves a Drive's Head only for the lease's holder, so a device that lost the
//! lease while offline can't Commit over the new holder's work: its Commits fail with
//! [`Error::LeaseLost`].

use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rand::RngCore;

use crate::engine::Head;
use crate::error::{Error, Result};
use crate::fetch::lock;
use crate::storage::Storage;
use crate::view::DriveView;

/// Who holds a Writer Lease: a random ID that each mount makes for itself. It names no
/// person or Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LeaseHolder([u8; 32]);

impl LeaseHolder {
    /// A new, random holder ID.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        Self(bytes)
    }

    /// The holder ID made of `bytes`.
    #[must_use]
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The ID's bytes, as the Coordinator sees them.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Who holds the lease, as a claim found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseStatus {
    /// This device holds the lease. `hand_over` says another device asked to take it
    /// over: Commit what is Pending, then release it.
    Held {
        /// Whether another device is waiting to take the lease over.
        hand_over: bool,
    },
    /// Another device holds the lease. Unless it renews, the lease expires in
    /// `expires_in`.
    Elsewhere {
        /// How long the holder's lease has left.
        expires_in: Duration,
    },
    /// Another device holds the lease, and has been asked to hand it over.
    Waiting {
        /// How long the holder's lease has left, if it stopped renewing.
        expires_in: Duration,
    },
}

/// What claiming the lease found: who holds it, and the Drive's Head at that moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseClaim {
    /// Who holds the lease.
    pub status: LeaseStatus,
    /// The Drive's Head as of the claim. A mount that just got the lease starts here, since
    /// no other device can move it now.
    pub head: Option<Head>,
}

/// The Coordinator's side of one Drive's Writer Lease, for one holder.
pub trait LeaseStore: Send + Sync {
    /// Claims the lease, or renews it if this holder already holds it. With `take_over`,
    /// asks another device that holds it to hand it over.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if the Coordinator could not be asked.
    fn claim(&self, take_over: bool) -> Result<LeaseClaim>;

    /// Lets go of the lease, if this holder holds it. A device waiting to take it over gets
    /// it at once.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if the Coordinator could not be asked.
    fn release(&self) -> Result<()>;
}

/// How long the Coordinator lets a lease go without renewal before another device may claim
/// it (SPEC §6). The Coordinator keeps the time; this is for telling the user.
pub const LEASE_EXPIRY: Duration = Duration::from_secs(120);

/// How many calls in a row may fail while a take-over waits before [`acquire`] gives up.
const WAIT_FAILURES: u32 = 5;

/// How often a hand-over that is waiting for its Commits checks whether the mount is
/// quitting.
const STOP_POLL: Duration = Duration::from_millis(250);

/// How often a holder renews its lease, and how often a take-over asks again. The defaults
/// are SPEC §6's.
#[derive(Debug, Clone, Copy)]
pub struct LeaseConfig {
    /// How often the holder renews the lease. The Coordinator lets it expire after 2 minutes
    /// without a renewal.
    pub renew_every: Duration,
    /// How often a device waiting to take the lease over asks again.
    pub poll: Duration,
}

impl Default for LeaseConfig {
    fn default() -> Self {
        Self {
            renew_every: Duration::from_secs(30),
            poll: Duration::from_secs(2),
        }
    }
}

/// Claims the lease for a mount that is starting.
///
/// Without `take_over` it claims once, and the answer is [`LeaseStatus::Held`] or
/// [`LeaseStatus::Elsewhere`]. With `take_over` it asks the holder to hand the lease over,
/// then asks again every [`LeaseConfig::poll`] until it holds it. `waiting` is called once,
/// with how long the holder's lease has left, if it has to wait.
///
/// # Errors
///
/// Returns the [`LeaseStore`]'s error if the Coordinator could not be asked: at once for the
/// first call, and after a few failed calls in a row while waiting.
pub fn acquire(
    leases: &dyn LeaseStore,
    take_over: bool,
    config: &LeaseConfig,
    waiting: impl FnMut(Duration),
) -> Result<LeaseClaim> {
    let claimed = acquire_unless(leases, take_over, config, waiting, || false)?;
    claimed.ok_or(Error::Internal(
        "a claim that can't be cancelled was cancelled",
    ))
}

/// [`acquire`], giving up once `cancelled` says so. It asks `cancelled` before each call
/// to the Coordinator, so a take-over stops waiting within one [`LeaseConfig::poll`]. Returns
/// `None` if it gave up. A take-over request it leaves behind lapses on its own (SPEC §5.6).
///
/// # Errors
///
/// As [`acquire`].
pub fn acquire_unless(
    leases: &dyn LeaseStore,
    take_over: bool,
    config: &LeaseConfig,
    mut waiting: impl FnMut(Duration),
    cancelled: impl Fn() -> bool,
) -> Result<Option<LeaseClaim>> {
    let mut told = false;
    let mut failures = 0;
    loop {
        if cancelled() {
            return Ok(None);
        }
        let claim = match leases.claim(take_over) {
            Ok(claim) => {
                failures = 0;
                claim
            }
            // Once the holder may have seen the request, giving up on one dropped call
            // would leave it read-only for nothing.
            Err(_) if told && failures + 1 < WAIT_FAILURES => {
                failures += 1;
                std::thread::sleep(config.poll);
                continue;
            }
            Err(err) => return Err(err),
        };
        match claim.status {
            LeaseStatus::Waiting { expires_in } if take_over => {
                if !told {
                    waiting(expires_in);
                    told = true;
                }
                std::thread::sleep(config.poll);
            }
            _ => return Ok(Some(claim)),
        }
    }
}

/// What happened to a mount's lease, for the mount to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LeaseEvent {
    /// Another device asked to take the lease over. The view is read-only from now on, and
    /// what is Pending is being Committed.
    HandingOver,
    /// What was Pending is Committed, and the lease went to the other device.
    HandedOver,
    /// Another device holds the lease now, so the view is read-only, and what is Pending
    /// can't be Committed. It happens when the lease expired while this device could not
    /// renew it.
    Lost,
    /// Renewing the lease failed; the keeper tries again. Carries why.
    RenewFailed(String),
}

/// Renews a mount's lease in the background, and hands it over when another device asks
/// (see the module docs).
///
/// [`release`](Self::release) stops it and lets go of the lease. Dropping it stops renewing
/// without letting go, as a crash would: the lease expires 2 minutes later.
pub struct LeaseKeeper {
    shared: Arc<Shared>,
    leases: Arc<dyn LeaseStore>,
    thread: Option<JoinHandle<()>>,
}

/// What the keeper's thread and its handle share.
struct Shared {
    state: Mutex<KeeperState>,
    stopped: Condvar,
}

struct KeeperState {
    stop: bool,
    /// Whether this device still holds the lease, as far as the keeper knows.
    held: bool,
}

impl Shared {
    /// Waits `period`, or less if the keeper is stopped. Returns whether it is still
    /// running.
    fn sleep(&self, period: Duration) -> bool {
        let (state, _) = self
            .stopped
            .wait_timeout_while(lock(&self.state), period, |s| !s.stop)
            .unwrap_or_else(PoisonError::into_inner);
        !state.stop
    }

    fn stop(&self) {
        lock(&self.state).stop = true;
        self.stopped.notify_all();
    }

    fn stopping(&self) -> bool {
        lock(&self.state).stop
    }

    fn held(&self) -> bool {
        lock(&self.state).held
    }

    fn let_go(&self) {
        lock(&self.state).held = false;
    }
}

impl LeaseKeeper {
    /// Starts renewing the lease of the mount serving `view`, which holds it now. `events`
    /// hears what happens to it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Internal`] if the thread cannot start.
    pub fn start<S: Storage + Send + Sync + 'static>(
        view: Arc<DriveView<S>>,
        leases: Arc<dyn LeaseStore>,
        config: LeaseConfig,
        events: impl Fn(LeaseEvent) + Send + 'static,
    ) -> Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(KeeperState {
                stop: false,
                held: true,
            }),
            stopped: Condvar::new(),
        });
        let thread = {
            let (shared, leases) = (Arc::clone(&shared), Arc::clone(&leases));
            std::thread::Builder::new()
                .name("slashfs-lease".to_string())
                .spawn(move || {
                    let keeper = Keeper {
                        view: &view,
                        leases: leases.as_ref(),
                        config: &config,
                        shared: &shared,
                        events: &events,
                    };
                    keeper.run();
                })
                .map_err(|_| Error::Internal("could not start the Writer Lease thread"))?
        };
        Ok(Self {
            shared,
            leases,
            thread: Some(thread),
        })
    }

    /// Stops renewing, and lets go of the lease if this device still holds it, so another
    /// device can take the Drive at once. Call it once nothing is Pending: what is still
    /// Pending then can't be Committed.
    ///
    /// # Errors
    ///
    /// Returns the [`LeaseStore`]'s error if the lease could not be released. It then
    /// expires on its own.
    pub fn release(mut self) -> Result<()> {
        self.shared.stop();
        if let Some(thread) = self.thread.take() {
            // A panic in the thread leaves nothing to stop.
            let _ = thread.join();
        }
        if self.shared.held() {
            self.leases.release()?;
            self.shared.let_go();
        }
        Ok(())
    }
}

impl Drop for LeaseKeeper {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

/// The keeper's thread.
struct Keeper<'a, S> {
    view: &'a DriveView<S>,
    leases: &'a dyn LeaseStore,
    config: &'a LeaseConfig,
    shared: &'a Shared,
    events: &'a (dyn Fn(LeaseEvent) + Send),
}

impl<S: Storage + Send + Sync + 'static> Keeper<'_, S> {
    /// Renews the lease until stopped, it is handed over, or it is lost.
    fn run(&self) {
        while self.shared.sleep(self.config.renew_every) {
            match self.leases.claim(false) {
                Ok(LeaseClaim {
                    status: LeaseStatus::Held { hand_over: false },
                    ..
                }) => {}
                Ok(LeaseClaim {
                    status: LeaseStatus::Held { hand_over: true },
                    ..
                }) => return self.hand_over(),
                Ok(_) => return self.lost(),
                Err(err) => self.renew_failed(&err),
            }
        }
    }

    /// Turns the view read-only, Commits what is Pending, then lets the lease go to the
    /// device that asked for it. It keeps renewing while Commits retry, so the lease can't
    /// expire before they land.
    fn hand_over(&self) {
        (self.events)(LeaseEvent::HandingOver);
        self.view.set_read_only();
        self.view.drain();
        let mut renewed = Instant::now();
        while !self
            .view
            .wait_until_committed(STOP_POLL.min(self.config.renew_every))
        {
            if self.view.status().blocked {
                // Nothing more can be Committed; holding on would only keep the other
                // device waiting.
                break;
            }
            if self.shared.stopping() {
                // The mount is quitting; `release` lets go once it is done.
                return;
            }
            if renewed.elapsed() < self.config.renew_every {
                continue;
            }
            renewed = Instant::now();
            match self.leases.claim(false) {
                Ok(LeaseClaim {
                    status: LeaseStatus::Held { .. },
                    ..
                }) => {}
                Ok(_) => return self.lost(),
                Err(err) => self.renew_failed(&err),
            }
        }
        match self.leases.release() {
            Ok(()) => {
                self.shared.let_go();
                (self.events)(LeaseEvent::HandedOver);
            }
            // The lease expires on its own 2 minutes after the last renewal, and the other
            // device gets it then. `release` tries once more when the mount quits.
            Err(err) => self.renew_failed(&err),
        }
    }

    fn lost(&self) {
        self.shared.let_go();
        self.view.lease_lost();
        (self.events)(LeaseEvent::Lost);
    }

    fn renew_failed(&self, err: &Error) {
        (self.events)(LeaseEvent::RenewFailed(crate::commit::describe(err)));
    }
}
