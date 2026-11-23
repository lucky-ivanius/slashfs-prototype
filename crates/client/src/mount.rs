//! Mounting a Drive, and unmounting it once nothing is Pending (SPEC §5.5–§5.7, ADR-0001,
//! ADR-0011, ADR-0012).
//!
//! [`start`] mounts a Drive on a thread of its own and returns a [`MountHandle`]. The mount:
//!
//! 1. refuses a Drive already mounted on this device, which the Drive's status socket
//!    tells, and, if asked, force-unmounts a mount of the Drive left by a server that
//!    stopped ([`MountOptions::clear_dead_mount`]);
//! 2. claims the Drive's Writer Lease. If another device holds it, the Drive mounts
//!    read-only, as of the Head it has then. With [`MountOptions::take_over`] the mount
//!    asks that device to hand the lease over and waits until it has Committed what it had
//!    Pending; [`MountControl::cancel`] stops the wait;
//! 3. serves and mounts the Drive through the platform's [`MountAdapter`], answers on its
//!    status socket, and Commits saved files a few seconds after the last change. While it
//!    holds the lease, it renews it, and hands it over if another device asks; it is
//!    read-only from then on;
//! 4. once the Drive is unmounted, by [`MountControl::unmount`] or by the user, Commits
//!    everything still Pending and waits for it, unless the user discards it
//!    ([`MountControl::discard`]) or a deadline passes ([`MountControl::quit_by`]). With a
//!    [`RecordStore`], it keeps the lost-Pending record while it does;
//! 5. lets go of the lease.
//!
//! The mount reports what happens as [`MountEvent`]s and, at any time, as a
//! [`DriveStatus`], with no wording for a UI: the front end words them.
//!
//! [`Mounts`] keeps several mounts at once, by Drive ID, and reports on them as they change,
//! as an app needs.
//!
//! [`mounted_drives`], [`query`] and [`unmount`] work on Drives mounted by any process on
//! this device, through the mount table and the status sockets, and
//! [`clear_dead_mounts`] force-unmounts those whose server is gone, as at a start after a
//! crash.
//!
//! Drive content stays in RAM: nothing is written to disk except the empty mountpoint
//! folder, the status socket and the lost-Pending record, none of which holds any data.

mod adapter;
mod mounts;
mod status;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail, ensure};
use slashfs_core::lease::{
    self, LeaseClaim, LeaseConfig, LeaseEvent, LeaseHolder, LeaseKeeper, LeaseStatus, LeaseStore,
};
use slashfs_core::view::{DriveView, ReaderConfig};
use slashfs_core::{CommitConfig, Committer, HeadStore, Status, Storage};

pub use adapter::{MountAdapter, MountedAt, MountedDrive, ServedMount, Serving};
pub use mounts::{MountReport, MountWatch, Mounts, NotReadOnly, TakeOverState};
pub use status::{DriveStatus, LastCommit, MountState, ReadOnlyReason, TakeOverPhase};

use crate::drives::{DriveDirectory, DriveLease, NamedDrive};
use crate::memory::{self, MemoryPressureSignal};
use crate::records::{self, RecordStore};

/// How many status requests in a row may go unanswered before [`unmount`] stops waiting.
/// Each waits up to 2 s, so this is about a minute.
const UNANSWERED_LIMIT: u32 = 30;

/// What a mount needs from the platform it runs on.
pub struct MountEnv<A> {
    /// Serves and mounts Drives.
    pub adapter: A,
    /// The private folder the mounts' status sockets go in.
    pub status_dir: PathBuf,
    /// The device's memory pressure.
    pub memory: Arc<dyn MemoryPressureSignal>,
    /// How each mount's view is sized for this device.
    pub reader: ReaderConfig,
    /// How often mounts check on things, and how long they wait.
    pub timings: Timings,
}

impl<A> std::fmt::Debug for MountEnv<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountEnv")
            .field("status_dir", &self.status_dir)
            .field("timings", &self.timings)
            .finish_non_exhaustive()
    }
}

/// How often mounts check on things, and how long they wait. The defaults are SPEC §6's.
#[derive(Debug, Clone, Copy)]
pub struct Timings {
    /// How often a mount checks whether it is still mounted.
    pub mount_poll: Duration,
    /// How long an unmount keeps retrying while the Drive is busy. Right after a large
    /// read, `umount` was seen failing with "Resource busy" for a moment with no file open,
    /// then succeeding.
    pub unmount_patience: Duration,
    /// How long an unmount waits between tries.
    pub unmount_retry: Duration,
    /// How often a quitting mount, and [`unmount`] waiting for it, check on Commits.
    pub drain_poll: Duration,
    /// How often they report what they are still waiting for.
    pub drain_note: Duration,
    /// How long a mount keeps answering on its status socket once nothing is Pending, so
    /// that a waiting [`unmount`] sees it before the socket goes.
    pub linger: Duration,
    /// How often a mount reads the memory-pressure level.
    pub memory_poll: Duration,
    /// How often a mount renews its Writer Lease, and asks again while taking it over.
    pub lease: LeaseConfig,
    /// When a mount's Commits start and how they retry.
    pub commit: CommitConfig,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            mount_poll: Duration::from_millis(500),
            unmount_patience: Duration::from_secs(3),
            unmount_retry: Duration::from_millis(250),
            drain_poll: Duration::from_millis(250),
            drain_note: Duration::from_secs(10),
            linger: Duration::from_millis(750),
            memory_poll: Duration::from_secs(1),
            lease: LeaseConfig::default(),
            commit: CommitConfig::default(),
        }
    }
}

/// How to mount a Drive.
#[derive(Clone)]
pub struct MountOptions {
    /// An empty folder to mount the Drive on, made if missing. See [`default_mountpoint`].
    pub mountpoint: PathBuf,
    /// Whether to take the Writer Lease over from the device holding it, and wait for it.
    pub take_over: bool,
    /// Who claims the Writer Lease: a new, random holder by default, or the one this
    /// device keeps for the Drive ([`kept_holder`](crate::holder::kept_holder)), so a
    /// restart after a crash gets back the lease it held (ADR-0012).
    pub holder: LeaseHolder,
    /// Whether to force-unmount a mount of this Drive at the mountpoint that a stopped
    /// server left behind, as a crash does. Its calls hang until then (the mount is `hard`).
    pub clear_dead_mount: bool,
    /// Where to keep the lost-Pending record while the mount quits, if anywhere.
    pub records: Option<Arc<dyn RecordStore>>,
}

impl MountOptions {
    /// Mounts at `mountpoint` with a new, random holder, no take-over, and no record.
    #[must_use]
    pub fn new(mountpoint: impl Into<PathBuf>) -> Self {
        Self {
            mountpoint: mountpoint.into(),
            take_over: false,
            holder: LeaseHolder::generate(),
            clear_dead_mount: false,
            records: None,
        }
    }
}

impl std::fmt::Debug for MountOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountOptions")
            .field("mountpoint", &self.mountpoint)
            .field("take_over", &self.take_over)
            .field("clear_dead_mount", &self.clear_dead_mount)
            .field("records", &self.records.is_some())
            .finish_non_exhaustive()
    }
}

/// What happened to a mount, for the front end to tell the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountEvent {
    /// A mount of the Drive left by a server that stopped was force-unmounted from
    /// `mountpoint`.
    DeadMountCleared {
        /// Where it was.
        mountpoint: PathBuf,
    },
    /// This device asked the holder of the Writer Lease to hand it over, and waits while
    /// the holder Commits what it has Pending.
    TakeOverWaiting {
        /// How long the holder's lease has left, if it has stopped.
        lease_expires_in: Duration,
    },
    /// The take-over is done: this device holds the Writer Lease.
    TookOver,
    /// Another device holds the Writer Lease, so the Drive mounts read-only, as it is now.
    HeldElsewhere {
        /// How long that device's lease has left, if it has stopped.
        lease_expires_in: Duration,
    },
    /// The Drive is mounted.
    Mounted {
        /// Where.
        mountpoint: PathBuf,
        /// Whether it takes no changes.
        read_only: bool,
    },
    /// Another device asked for the Writer Lease. The Drive takes no more changes, and
    /// Commits what it has Pending before it lets go.
    HandingOver,
    /// Everything saved here is Committed, and the other device writes to the Drive now.
    /// The mount stays read-only.
    HandedOver,
    /// Another device took the Writer Lease while this one could not renew it, so the
    /// mount is read-only now, and what is Pending can't be Committed.
    LeaseLost,
    /// Renewing the Writer Lease failed; the mount tries again.
    RenewFailed {
        /// Why, in the engine's own words.
        why: String,
    },
    /// The Drive was unmounted from `mountpoint`, and what is Pending is being Committed.
    Unmounted {
        /// Where it was mounted.
        mountpoint: PathBuf,
    },
    /// The unmounted Drive is still Committing what it has Pending. Sent when that starts,
    /// then every [`Timings::drain_note`] while it lasts.
    Committing {
        /// The Pending bytes of file content.
        pending_bytes: u64,
        /// Why the latest try failed, if it did.
        last_error: Option<String>,
    },
    /// Everything that was Pending when the Drive was unmounted is Committed.
    AllCommitted,
    /// The Writer Lease could not be let go, so another device waits until it expires
    /// ([`LEASE_EXPIRY`](slashfs_core::lease::LEASE_EXPIRY)).
    LeaseKept {
        /// Why.
        why: String,
    },
}

/// Where a mount is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountPhase {
    /// Claiming the Writer Lease, or waiting for a take-over, and mounting.
    Starting,
    /// Mounted and served.
    Serving,
    /// Unmounted, and Committing what is Pending.
    Quitting,
    /// Over.
    Done,
}

/// The Drive is already mounted on this device.
#[derive(Debug, thiserror::Error)]
#[error("Drive {drive:?} is already mounted on this device")]
pub struct AlreadyMounted {
    /// The Drive's name.
    pub drive: String,
}

/// The mount was cancelled before the Drive was mounted.
#[derive(Debug, thiserror::Error)]
#[error("the mount was cancelled before the Drive was mounted")]
pub struct Cancelled;

/// The server stopped while the Drive was mounted. The mount is left on a dead server, and
/// calls on it hang until it is force-unmounted.
#[derive(Debug, thiserror::Error)]
#[error("the server of the Drive mounted at {} stopped ({why})", mountpoint.display())]
pub struct ServerStopped {
    /// Why it stopped.
    pub why: String,
    /// Where the Drive is still mounted.
    pub mountpoint: PathBuf,
}

/// Saved changes a quitting mount gave up on.
#[derive(Debug, thiserror::Error)]
#[error("{pending_bytes} bytes of saved changes were not Committed ({reason}), so they are lost")]
pub struct ChangesLost {
    /// The Pending bytes of file content given up on (0 when only names or folders
    /// changed).
    pub pending_bytes: u64,
    /// Why.
    pub reason: LossReason,
}

/// Why a quitting mount gave up on what it had Pending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LossReason {
    /// The user chose to discard it ([`MountControl::discard`]).
    Discarded,
    /// Commits had stopped, because another writer moved the Head or took the Writer
    /// Lease. Carries the engine's words for which.
    Blocked(String),
    /// The deadline set with [`MountControl::quit_by`] passed. Carries why the latest try
    /// failed, if it did.
    OutOfTime(Option<String>),
}

impl std::fmt::Display for LossReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Discarded => f.write_str("they were discarded"),
            Self::Blocked(why) => f.write_str(why),
            Self::OutOfTime(None) => f.write_str("there was no time left to finish"),
            Self::OutOfTime(Some(e)) => {
                write!(
                    f,
                    "there was no time left to finish; the last try failed: {e}"
                )
            }
        }
    }
}

/// A mount's server stopped answering its status socket, so it may still be Committing.
#[derive(Debug, thiserror::Error)]
#[error("the Drive's server stopped answering")]
pub struct NotAnswering;

/// A mount's server stopped answering with changes still Pending.
#[derive(Debug, thiserror::Error)]
#[error("the server of Drive {drive:?} stopped with {pending_bytes} bytes not Committed")]
pub struct StoppedWithPending {
    /// The Drive's name.
    pub drive: String,
    /// The Pending bytes of file content it had last.
    pub pending_bytes: u64,
}

type Events = Arc<dyn Fn(MountEvent) + Send + Sync>;

/// Unmounts the Drive at a mountpoint, forcibly if asked.
type Unmounter = Box<dyn Fn(&Path, bool) -> io::Result<()> + Send + Sync>;

/// The status of a mount's view.
type ViewStatus = Box<dyn Fn() -> Status + Send + Sync>;

/// Locks `mutex`, even if a thread panicked while holding it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the front end has asked of a mount, and what the mount knows about itself beyond
/// its view.
struct Control {
    phase: MountPhase,
    /// Where the Drive is mounted, once it is.
    mountpoint: Option<PathBuf>,
    cancelled: bool,
    discard: bool,
    deadline: Option<Instant>,
    read_only: Option<ReadOnlyReason>,
    take_over: Option<TakeOverPhase>,
    /// When the mount read the Head it started from.
    head_read_at: Option<SystemTime>,
}

/// What a mount's thread and its handles share.
struct Shared {
    drive: String,
    unmount: Unmounter,
    control: Mutex<Control>,
    changed: Condvar,
    view: OnceLock<ViewStatus>,
}

impl Shared {
    fn control(&self) -> MutexGuard<'_, Control> {
        lock(&self.control)
    }

    /// Changes the control state and wakes the mount's thread.
    fn update(&self, change: impl FnOnce(&mut Control)) {
        change(&mut self.control());
        self.changed.notify_all();
    }

    /// Waits up to `timeout`, or less if the front end asks something.
    fn wait(&self, timeout: Duration) {
        let guard = self.control();
        // A timeout or a wake-up both mean: look again.
        let _ = self.changed.wait_timeout(guard, timeout);
    }

    fn status(&self) -> DriveStatus {
        // The view first, without holding the control lock.
        let view = self.view.get().map(|status| status());
        let control = self.control();
        let state = match (control.phase, control.read_only) {
            (MountPhase::Serving, Some(reason)) => MountState::ReadOnly(reason),
            (MountPhase::Serving, None) => MountState::Writable,
            _ => MountState::NotMounted,
        };
        let last_commit = view
            .as_ref()
            .and_then(|s| s.last_commit.as_ref())
            .map(LastCommit::from);
        let head_as_of = match state {
            MountState::ReadOnly(_) => last_commit.as_ref().map(|c| c.at).or(control.head_read_at),
            _ => None,
        };
        DriveStatus {
            drive: self.drive.clone(),
            state,
            take_over: control.take_over,
            pending_bytes: view.as_ref().map_or(0, |s| s.pending_bytes),
            pending: view.as_ref().is_some_and(|s| s.pending),
            committing: view.as_ref().is_some_and(|s| s.committing),
            blocked: view.as_ref().is_some_and(|s| s.blocked),
            last_commit,
            head_as_of,
            last_error: view.and_then(|s| s.last_error),
        }
    }
}

/// Tells a running mount what the front end wants, and reads its status. Clones talk to
/// the same mount.
#[derive(Clone)]
pub struct MountControl {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for MountControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountControl")
            .field("drive", &self.shared.drive)
            .field("phase", &self.phase())
            .finish_non_exhaustive()
    }
}

impl MountControl {
    /// The mount's status now.
    #[must_use]
    pub fn status(&self) -> DriveStatus {
        self.shared.status()
    }

    /// Where the mount is in its life.
    #[must_use]
    pub fn phase(&self) -> MountPhase {
        self.shared.control().phase
    }

    /// Stops a mount that is still starting, such as one waiting for a take-over. It stops
    /// within one [`LeaseConfig::poll`], having mounted nothing, and
    /// [`MountHandle::wait`] returns [`Cancelled`]. A take-over request it leaves behind
    /// lapses on its own (SPEC §5.6). Once the Drive is mounted, this does nothing.
    pub fn cancel(&self) {
        self.shared.update(|c| c.cancelled = true);
    }

    /// Unmounts the Drive, which then Commits what is Pending. A mount still starting is
    /// cancelled instead, and one already unmounted is left be.
    ///
    /// # Errors
    ///
    /// Returns an error if the unmount fails, for example because files are open on the
    /// Drive and `force` is off. With `force` the Drive unmounts even then, and calls on
    /// those files fail from then on.
    pub fn unmount(&self, force: bool) -> io::Result<()> {
        let (phase, mountpoint) = {
            let control = self.shared.control();
            (control.phase, control.mountpoint.clone())
        };
        match (phase, mountpoint) {
            (MountPhase::Starting, _) => {
                self.cancel();
                Ok(())
            }
            (MountPhase::Serving, Some(mountpoint)) => (self.shared.unmount)(&mountpoint, force),
            _ => Ok(()),
        }
    }

    /// Gives up on what is Pending once the Drive is unmounted, instead of waiting for it
    /// to be Committed ("Quit Anyway"). [`MountHandle::wait`] then returns
    /// [`ChangesLost`] with [`LossReason::Discarded`] if anything was left.
    pub fn discard(&self) {
        self.shared.update(|c| c.discard = true);
    }

    /// Gives up on what is still Pending at `deadline`, as at logout, when the platform
    /// allows only so long. [`MountHandle::wait`] then returns [`ChangesLost`] with
    /// [`LossReason::OutOfTime`]. An earlier deadline already set stays.
    pub fn quit_by(&self, deadline: Instant) {
        self.shared.update(|c| {
            c.deadline = Some(c.deadline.map_or(deadline, |d| d.min(deadline)));
        });
    }
}

/// A mount running on its own thread.
#[derive(Debug)]
pub struct MountHandle {
    control: MountControl,
    thread: JoinHandle<Result<()>>,
}

impl MountHandle {
    /// A control for the mount, which can be moved to another thread.
    #[must_use]
    pub fn control(&self) -> MountControl {
        self.control.clone()
    }

    /// The mount's status now.
    #[must_use]
    pub fn status(&self) -> DriveStatus {
        self.control.status()
    }

    /// Waits until the mount is over: unmounted, with everything that was Pending
    /// Committed or given up on, and the Writer Lease let go.
    ///
    /// # Errors
    ///
    /// Returns an error if the Drive could not be mounted, its server stopped, or changes
    /// were given up on ([`ChangesLost`]). [`AlreadyMounted`] and [`Cancelled`] say why
    /// nothing was mounted.
    pub fn wait(self) -> Result<()> {
        self.thread
            .join()
            .unwrap_or_else(|_| Err(anyhow!("the mount of the Drive panicked")))
    }
}

/// Mounts `drive` on a thread of its own, as the module docs describe. `storage` is where
/// its content lives, and `directory` the Coordinator that keeps its Head and Writer Lease.
/// `events` hears what happens to the mount, on the mount's own threads.
///
/// # Errors
///
/// Returns an error if the thread can't start. Everything else that goes wrong comes from
/// [`MountHandle::wait`].
pub fn start<A: MountAdapter, S: Storage + Send + Sync + 'static>(
    env: &Arc<MountEnv<A>>,
    storage: Arc<S>,
    directory: Arc<dyn DriveDirectory>,
    drive: NamedDrive,
    options: MountOptions,
    events: impl Fn(MountEvent) + Send + Sync + 'static,
) -> Result<MountHandle> {
    let unmount = {
        let env = Arc::clone(env);
        move |mountpoint: &Path, force: bool| match env.adapter.unmount(mountpoint, false) {
            Err(_) if force => unmount_patiently(&env, mountpoint, true),
            gentle => gentle,
        }
    };
    let shared = Arc::new(Shared {
        drive: drive.name.clone(),
        unmount: Box::new(unmount),
        control: Mutex::new(Control {
            phase: MountPhase::Starting,
            mountpoint: None,
            cancelled: false,
            discard: false,
            deadline: None,
            read_only: None,
            take_over: None,
            head_read_at: None,
        }),
        changed: Condvar::new(),
        view: OnceLock::new(),
    });
    let thread = {
        let (env, shared) = (Arc::clone(env), Arc::clone(&shared));
        let events: Events = Arc::new(events);
        std::thread::Builder::new()
            .name("slashfs-mount".to_string())
            .spawn(move || {
                let mount = Mount {
                    env: &env,
                    drive: &drive,
                    shared: &shared,
                    events: &events,
                };
                let ran = mount.run(storage, directory, options);
                shared.update(|c| c.phase = MountPhase::Done);
                ran
            })
            .context("starting the mount's thread")?
    };
    Ok(MountHandle {
        control: MountControl { shared },
        thread,
    })
}

/// One mount, as its thread runs it.
struct Mount<'a, A> {
    env: &'a MountEnv<A>,
    drive: &'a NamedDrive,
    shared: &'a Arc<Shared>,
    events: &'a Events,
}

impl<A: MountAdapter> Mount<'_, A> {
    fn run<S: Storage + Send + Sync + 'static>(
        &self,
        storage: Arc<S>,
        directory: Arc<dyn DriveDirectory>,
        options: MountOptions,
    ) -> Result<()> {
        let (env, name) = (self.env, &self.drive.name);
        let tag = drive_tag(&self.drive.drive.id);
        let socket = status::socket_path(&env.status_dir, &tag);
        // Two mounts of one Drive would be two writers racing for its Head. The status
        // socket refuses a second one again, in case one starts in the meantime.
        let answering = status::query(&socket)
            .with_context(|| format!("checking whether Drive {name:?} is mounted"))?;
        if answering.is_some() {
            return Err(AlreadyMounted {
                drive: name.clone(),
            }
            .into());
        }
        if options.clear_dead_mount {
            self.clear_dead_mount(&options.mountpoint, &tag)?;
        }
        let mountpoint = prepare_mountpoint(&env.adapter, &options.mountpoint)?;

        // Claimed last before mounting, so the Head it reads is the one the mount starts
        // from.
        let lease = Arc::new(DriveLease::with_holder(
            directory,
            self.drive.drive.id,
            options.holder,
        ));
        let claim = self.claim_writer_lease(lease.as_ref(), options.take_over)?;
        let writable = matches!(claim.status, LeaseStatus::Held { .. });
        let view = Arc::new(DriveView::new(
            storage,
            &self.drive.drive,
            claim.head,
            env.reader,
        ));
        if !writable {
            view.set_read_only();
        }
        self.shared.view.get_or_init(|| {
            let view = Arc::clone(&view);
            Box::new(move || view.status())
        });
        self.shared.update(|c| {
            c.head_read_at = Some(SystemTime::now());
            c.read_only = (!writable).then_some(ReadOnlyReason::HeldElsewhere);
        });
        memory::watch(&view, Arc::clone(&env.memory), env.timings.memory_poll);

        let (committer, keeper) = match self.start_background(&view, &lease, writable) {
            Ok(started) => started,
            Err(e) => {
                // Nothing was saved yet, so another device may have the Drive at once.
                if writable && let Err(released) = lease.release() {
                    self.lease_kept(&released.into());
                }
                return Err(e);
            }
        };
        let (status_server, mut served) =
            match self.serve(&view, &tag, socket, &mountpoint, writable) {
                Ok(serving) => serving,
                Err(e) => {
                    // Nothing is mounted, so nothing was saved: let another device have it.
                    drop(committer);
                    self.release(keeper);
                    return Err(e);
                }
            };
        self.shared.update(|c| {
            c.phase = MountPhase::Serving;
            c.mountpoint = Some(mountpoint.clone());
        });
        (self.events)(MountEvent::Mounted {
            mountpoint: mountpoint.clone(),
            read_only: !writable,
        });

        let served_ok = self.watch(&mut served, &mountpoint);
        if served_ok.is_ok() {
            (self.events)(MountEvent::Unmounted {
                mountpoint: mountpoint.clone(),
            });
        }
        self.shared.update(|c| c.phase = MountPhase::Quitting);
        // Whatever stopped the mount, what was saved still goes to 0G.
        let drained = self.drain(&view, &committer, options.records.as_deref());
        if drained.is_ok() {
            std::thread::sleep(env.timings.linger);
        }
        let outcome = served_ok.and(drained);
        // After a failure, stop the Committer before the server goes. A write may be
        // waiting for room in a full Pending buffer; stopping the server waits for it, and
        // nothing would ever make room. Stopping the Committer fails that write. Dropping
        // it does not wait for a Commit in flight.
        let committer = if outcome.is_ok() {
            Some(committer)
        } else {
            drop(committer);
            None
        };
        drop(served);
        if let Some(committer) = committer {
            // Nothing is Pending, so this returns at once.
            committer.stop();
        }
        drop(status_server);
        // Last, once what was saved is Committed (or given up on), so another device can
        // write at once. If it fails, the lease expires on its own.
        self.release(keeper);
        outcome
    }

    /// Force-unmounts a mount of the Drive with tag `tag` from `mountpoint` if a stopped
    /// server left it there. Call it only once no server answers on the Drive's status
    /// socket.
    fn clear_dead_mount(&self, mountpoint: &Path, tag: &str) -> Result<()> {
        let wanted = resolve_mountpoint(mountpoint)?;
        let left = self
            .env
            .adapter
            .mounted_at(&wanted)
            .context("reading the mount table")?;
        // Anything else mounted there is for `prepare_mountpoint` to refuse.
        if left.and_then(|m| m.drive_tag).as_deref() != Some(tag) {
            return Ok(());
        }
        unmount_patiently(self.env, &wanted, true)
            .with_context(|| format!("force-unmounting {}", mountpoint.display()))?;
        (self.events)(MountEvent::DeadMountCleared {
            mountpoint: mountpoint.to_path_buf(),
        });
        Ok(())
    }

    /// Claims the Writer Lease, waiting for the holder to hand it over if `take_over`, until
    /// the front end cancels.
    fn claim_writer_lease(&self, lease: &dyn LeaseStore, take_over: bool) -> Result<LeaseClaim> {
        let claim = lease::acquire_unless(
            lease,
            take_over,
            &self.env.timings.lease,
            |lease_expires_in| {
                self.shared.update(|c| {
                    c.take_over = Some(TakeOverPhase::Waiting { lease_expires_in });
                });
                (self.events)(MountEvent::TakeOverWaiting { lease_expires_in });
            },
            || self.shared.control().cancelled,
        )
        .with_context(|| format!("claiming the Writer Lease of Drive {:?}", self.drive.name));
        self.shared.update(|c| c.take_over = None);
        let Some(claim) = claim? else {
            return Err(Cancelled.into());
        };
        match claim.status {
            LeaseStatus::Held { .. } if take_over => (self.events)(MountEvent::TookOver),
            LeaseStatus::Held { .. } => {}
            LeaseStatus::Elsewhere { expires_in } | LeaseStatus::Waiting { expires_in } => {
                (self.events)(MountEvent::HeldElsewhere {
                    lease_expires_in: expires_in,
                });
            }
        }
        Ok(claim)
    }

    /// Starts Committing the mount's changes and, if it holds the Writer Lease, renewing
    /// the lease.
    fn start_background<S: Storage + Send + Sync + 'static>(
        &self,
        view: &Arc<DriveView<S>>,
        lease: &Arc<DriveLease<dyn DriveDirectory>>,
        writable: bool,
    ) -> Result<(Committer<S>, Option<LeaseKeeper>)> {
        let committer = Committer::start(
            Arc::clone(view),
            Arc::clone(lease) as Arc<dyn HeadStore>,
            self.env.timings.commit,
        )?;
        if !writable {
            return Ok((committer, None));
        }
        let (shared, events) = (Arc::clone(self.shared), Arc::clone(self.events));
        let keeper = LeaseKeeper::start(
            Arc::clone(view),
            Arc::clone(lease) as Arc<dyn LeaseStore>,
            self.env.timings.lease,
            move |event| {
                let event = match event {
                    LeaseEvent::HandingOver => {
                        // The view takes no changes from here on.
                        shared.update(|c| {
                            c.take_over = Some(TakeOverPhase::HandingOver);
                            c.read_only = Some(ReadOnlyReason::HeldElsewhere);
                        });
                        MountEvent::HandingOver
                    }
                    LeaseEvent::HandedOver => {
                        shared.update(|c| c.take_over = None);
                        MountEvent::HandedOver
                    }
                    LeaseEvent::Lost => {
                        shared.update(|c| {
                            c.take_over = None;
                            c.read_only = Some(ReadOnlyReason::LeaseLost);
                        });
                        MountEvent::LeaseLost
                    }
                    LeaseEvent::RenewFailed(why) => MountEvent::RenewFailed { why },
                    _ => return,
                };
                events(event);
            },
        )?;
        Ok((committer, Some(keeper)))
    }

    /// Starts answering on the status socket, then serves and mounts the Drive, unless the
    /// front end cancelled the mount first.
    fn serve<S: Storage + Send + Sync + 'static>(
        &self,
        view: &Arc<DriveView<S>>,
        tag: &str,
        socket: PathBuf,
        mountpoint: &Path,
        writable: bool,
    ) -> Result<(status::StatusServer, A::Served)> {
        if self.shared.control().cancelled {
            return Err(Cancelled.into());
        }
        let status_server = status::serve(socket, {
            let shared = Arc::clone(self.shared);
            move || shared.status()
        })?;
        let served = self
            .env
            .adapter
            .serve(Arc::clone(view), tag, mountpoint, !writable)
            .with_context(|| format!("mounting the Drive at {}", mountpoint.display()))?;
        Ok((status_server, served))
    }

    /// Waits until the Drive is unmounted, or its server stops.
    fn watch(&self, served: &mut A::Served, mountpoint: &Path) -> Result<()> {
        loop {
            match served.check()? {
                Serving::Mounted => self.shared.wait(self.env.timings.mount_poll),
                Serving::Unmounted => return Ok(()),
                Serving::Stopped(why) => {
                    return Err(ServerStopped {
                        why,
                        mountpoint: mountpoint.to_path_buf(),
                    }
                    .into());
                }
            }
        }
    }

    /// Commits everything still Pending, and waits for it (SPEC §5.5: unmount and quit wait
    /// until nothing is Pending), unless the front end discards it or its deadline passes.
    fn drain<S: Storage + Send + Sync + 'static>(
        &self,
        view: &DriveView<S>,
        committer: &Committer<S>,
        records: Option<&dyn RecordStore>,
    ) -> Result<()> {
        let drive_id = &self.drive.drive.id;
        committer.drain();
        let status = view.status();
        if let Some(records) = records
            && (status.pending || status.committing)
            && let Err(error) = records::note_pending(records, drive_id, status.pending_bytes)
        {
            tracing::warn!(
                error = format!("{error:#}"),
                "could not keep the lost-Pending record; if this quit is cut short, the next \
                 start can't tell what was lost"
            );
        }
        let clear_record = || {
            if let Some(records) = records
                && let Err(error) = records::clear_pending(records, drive_id)
            {
                tracing::warn!(
                    error = format!("{error:#}"),
                    "could not delete the lost-Pending record"
                );
            }
        };
        let mut noted: Option<Instant> = None;
        loop {
            let status = view.status();
            if !status.pending && !status.committing {
                if noted.is_some() {
                    (self.events)(MountEvent::AllCommitted);
                }
                clear_record();
                return Ok(());
            }
            let (discard, deadline) = {
                let control = self.shared.control();
                (control.discard, control.deadline)
            };
            let gave_up = if status.blocked {
                Some(LossReason::Blocked(
                    status
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "another Commit moved the Drive's Head".to_string()),
                ))
            } else if discard {
                // The user chose this, so there is nothing to tell them at the next start.
                clear_record();
                Some(LossReason::Discarded)
            } else if deadline.is_some_and(|at| Instant::now() >= at) {
                Some(LossReason::OutOfTime(status.last_error.clone()))
            } else {
                None
            };
            if let Some(reason) = gave_up {
                return Err(ChangesLost {
                    pending_bytes: status.pending_bytes,
                    reason,
                }
                .into());
            }
            if noted.is_none_or(|at| at.elapsed() >= self.env.timings.drain_note) {
                (self.events)(MountEvent::Committing {
                    pending_bytes: status.pending_bytes,
                    last_error: status.last_error,
                });
                noted = Some(Instant::now());
            }
            self.shared.wait(self.env.timings.drain_poll);
        }
    }

    /// Lets go of the Writer Lease, if the mount holds it.
    fn release(&self, keeper: Option<LeaseKeeper>) {
        if let Some(keeper) = keeper
            && let Err(e) = keeper.release()
        {
            self.lease_kept(&e.into());
        }
    }

    fn lease_kept(&self, error: &anyhow::Error) {
        (self.events)(MountEvent::LeaseKept {
            why: format!("{error:#}"),
        });
    }
}

/// A short, non-secret name for a Drive's export and status socket: the first 4 bytes of
/// its Drive ID, in hex. The Drive ID is already public in every Pack's 0G tag (SPEC §8),
/// while its name is not.
#[must_use]
pub fn drive_tag(drive_id: &[u8; 32]) -> String {
    crate::hex(&drive_id[..4])
}

/// `~/slashfs/<Drive name>`, where Drives mount; `/Volumes` would need root (SPEC §10).
///
/// # Errors
///
/// Returns an error if `HOME` is not set.
pub fn default_mountpoint(name: &str) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join("slashfs").join(name))
}

/// Makes the mountpoint if needed and checks it is an empty folder with nothing mounted on
/// it. A `.DS_Store` alone still counts as empty: Finder leaves one behind when it shows
/// the folder while no Drive is mounted. Returns the path the mount table would list.
///
/// # Errors
///
/// Returns an error if something is mounted there, it is not a folder, or it is not
/// empty.
pub fn prepare_mountpoint<A: MountAdapter>(adapter: &A, path: &Path) -> Result<PathBuf> {
    // Check the mount table first: looking inside a mounted Drive could block on it.
    let wanted = resolve_mountpoint(path)?;
    if let Some(existing) = adapter
        .mounted_at(&wanted)
        .context("reading the mount table")?
    {
        bail!(
            "{} is already mounted at {}",
            existing.source,
            path.display()
        );
    }
    std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    let canonical = path
        .canonicalize()
        .with_context(|| format!("resolving {}", path.display()))?;
    let mut entries = std::fs::read_dir(&canonical)
        .with_context(|| format!("reading {}", path.display()))?
        .filter(|e| e.as_ref().map_or(true, |e| e.file_name() != ".DS_Store"));
    ensure!(
        entries.next().is_none(),
        "{} is not empty; mounting over it would hide its files",
        path.display()
    );
    Ok(canonical)
}

/// The path the mount table would list for `path`, without looking inside `path` itself,
/// which may be a mounted Drive. Only its parent is resolved.
fn resolve_mountpoint(path: &Path) -> Result<PathBuf> {
    let absolute =
        std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))?;
    let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) else {
        return Ok(absolute);
    };
    Ok(match parent.canonicalize() {
        Ok(parent) => parent.join(name),
        Err(_) => absolute,
    })
}

/// Unmounts, retrying for up to [`Timings::unmount_patience`] in case the platform is
/// briefly busy with the Drive. Returns the last failure if it never succeeds.
fn unmount_patiently<A: MountAdapter>(
    env: &MountEnv<A>,
    mountpoint: &Path,
    force: bool,
) -> io::Result<()> {
    let give_up = Instant::now() + env.timings.unmount_patience;
    loop {
        match env.adapter.unmount(mountpoint, force) {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= give_up => return Err(e),
            Err(_) => std::thread::sleep(env.timings.unmount_retry),
        }
    }
}

/// Force-unmounts every slashfs Drive on this device whose server is gone, as a crash
/// leaves them, and returns where each was. A dead mount is `hard`, so calls on it hang
/// until then. A Drive whose server still answers on its status socket, in this process or
/// another, is left be. A start runs this before mounting anything, since it needs neither
/// the network nor the Keychain. A dead mount that won't unmount is not returned; the
/// failure is logged by Drive tag, since the mountpoint names the Drive.
///
/// # Errors
///
/// Returns an error if the mount table can't be read.
pub fn clear_dead_mounts<A: MountAdapter>(env: &MountEnv<A>) -> Result<Vec<PathBuf>> {
    let mut cleared = Vec::new();
    for drive in mounted_drives(env)? {
        // A server that answers with something unreadable is still there.
        if !matches!(query(env, &drive), Ok(None)) {
            continue;
        }
        match unmount_patiently(env, &drive.mountpoint, true) {
            Ok(()) => cleared.push(drive.mountpoint),
            Err(error) => tracing::warn!(
                drive = drive.tag,
                kind = %error.kind(),
                "a dead mount could not be unmounted"
            ),
        }
    }
    Ok(cleared)
}

/// Every slashfs Drive mounted on this device, by any process.
///
/// # Errors
///
/// Returns an error if the mount table can't be read.
pub fn mounted_drives<A: MountAdapter>(env: &MountEnv<A>) -> Result<Vec<MountedDrive>> {
    env.adapter.drives().context("reading the mount table")
}

/// The slashfs Drive mounted at `path`, if one is.
///
/// # Errors
///
/// Returns an error if `path` can't be resolved or the mount table can't be read.
pub fn find_mounted<A: MountAdapter>(
    env: &MountEnv<A>,
    path: &Path,
) -> Result<Option<MountedDrive>> {
    let wanted = resolve_mountpoint(path)?;
    Ok(mounted_drives(env)?
        .into_iter()
        .find(|m| m.mountpoint == wanted))
}

/// What the mount of `drive` says about itself, or `None` if its server does not answer.
///
/// # Errors
///
/// Returns an error if its server answers with something that can't be read.
pub fn query<A>(env: &MountEnv<A>, drive: &MountedDrive) -> Result<Option<DriveStatus>> {
    status::query(&status::socket_path(&env.status_dir, &drive.tag))
}

/// Whether Drive `drive_id` is mounted and served on this device now, by any process.
#[must_use]
pub fn is_mounted_here<A>(env: &MountEnv<A>, drive_id: &[u8; 32]) -> bool {
    let socket = status::socket_path(&env.status_dir, &drive_tag(drive_id));
    matches!(status::query(&socket), Ok(Some(_)))
}

/// Unmounts `drive`, whichever process serves it, and waits until its server has
/// Committed everything that was Pending and stopped. `waiting` hears the server's status
/// when the wait starts, then every [`Timings::drain_note`] while it lasts.
///
/// # Errors
///
/// Returns an error if the unmount fails (for example because files are open and `force`
/// is off), the server stops answering for about a minute, or it stops with changes still
/// Pending ([`StoppedWithPending`]). A server that stops answering is [`NotAnswering`].
pub fn unmount<A: MountAdapter>(
    env: &MountEnv<A>,
    drive: &MountedDrive,
    force: bool,
    mut waiting: impl FnMut(&DriveStatus),
) -> Result<()> {
    unmount_patiently(env, &drive.mountpoint, force)
        .with_context(|| format!("unmounting {}", drive.mountpoint.display()))?;
    let socket = status::socket_path(&env.status_dir, &drive.tag);
    let mut last: Option<DriveStatus> = None;
    let mut noted: Option<Instant> = None;
    let mut unanswered = 0;
    loop {
        let status = match status::query(&socket) {
            // The server has stopped and taken its socket with it.
            Ok(None) => break,
            Ok(Some(status)) => status,
            // A server busy enough not to answer in time is still there, but one that
            // never answers again has hung.
            Err(e) => {
                unanswered += 1;
                if unanswered >= UNANSWERED_LIMIT {
                    return Err(e.context(NotAnswering));
                }
                std::thread::sleep(env.timings.drain_poll);
                continue;
            }
        };
        unanswered = 0;
        if status.busy() && noted.is_none_or(|at| at.elapsed() >= env.timings.drain_note) {
            waiting(&status);
            noted = Some(Instant::now());
        }
        last = Some(status);
        std::thread::sleep(env.timings.drain_poll);
    }
    if let Some(status) = last.filter(DriveStatus::busy) {
        return Err(StoppedWithPending {
            drive: status.drive,
            pending_bytes: status.pending_bytes,
        }
        .into());
    }
    Ok(())
}
