//! The Drives one Client keeps mounted at once, by Drive ID, as an app does (SPEC §5.8).
//!
//! [`Mounts`] starts each mount with [`start`](super::start) and keeps it until the next
//! mount of the same Drive replaces it, so a front end can still see how a mount ended. It
//! reports every mount as a [`MountReport`], at once with [`Mounts::reports`] or whenever
//! one changes with [`Mounts::watch`]. [`Mounts::unmount_all`] unmounts every Drive and
//! waits until each has Committed what it had Pending, as Quit does, unless
//! [`Mounts::discard_all`] gives up on it ("Quit Anyway") or the deadline
//! [`Mounts::quit_all_by`] sets passes, as at logout.
//!
//! [`Mounts::take_over`] makes a Drive mounted read-only here writable ("Make writable
//! here", SPEC §5.6). The read-only mount keeps serving while the device holding the Writer
//! Lease Commits what it has Pending and hands the lease over. Only then is it unmounted,
//! and the Drive mounted again with the lease, from the Head that device's last Commit
//! made. [`Mounts::cancel_take_over`] stops the wait, and the Drive stays read-only.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use slashfs_core::Storage;
use slashfs_core::lease::{self, LeaseStatus, LeaseStore};

use super::{
    AlreadyMounted, DriveStatus, MountAdapter, MountControl, MountEnv, MountOptions, MountPhase,
    MountState, lock,
};
use crate::drives::{DriveDirectory, DriveLease, NamedDrive};

/// One mount of a Drive, as [`Mounts`] reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountReport {
    /// The Drive's ID.
    pub drive_id: [u8; 32],
    /// Where the Drive is mounted, or was to be, as the mount was asked to.
    pub mountpoint: PathBuf,
    /// Where the mount is in its life. It is [`MountPhase::Done`] only once
    /// [`failure`](Self::failure) is known, so a mount that failed is never reported as
    /// over without it.
    pub phase: MountPhase,
    /// What the mount says about itself.
    pub status: DriveStatus,
    /// Why the mount failed, once it is over, in the engine's own words. `None` while it
    /// runs and after an unmount, by the Client or the user.
    pub failure: Option<String>,
    /// How a take-over of this read-only mount is going ([`Mounts::take_over`]), if one was
    /// asked for. The mount that takes over is a new one, which reports `None`.
    pub take_over: Option<TakeOverState>,
}

/// How a [`Mounts::take_over`] is going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakeOverState {
    /// This device asked for the Writer Lease, and waits while the device holding it
    /// Commits what it has Pending. The read-only mount keeps serving meanwhile.
    Waiting,
    /// The other device let go: the read-only mount is unmounting, and the Drive mounts
    /// again with the lease. It can't be cancelled any more.
    Switching,
    /// The take-over stopped, in the engine's own words, and the Drive stays read-only.
    Failed(String),
}

/// The Drive is not mounted read-only here with nothing Pending, so [`Mounts::take_over`]
/// has nothing to make writable.
#[derive(Debug, thiserror::Error)]
#[error("Drive {drive:?} is not mounted read-only here, so it can't be made writable")]
pub struct NotReadOnly {
    /// The Drive's name.
    pub drive: String,
}

/// One mount [`Mounts`] keeps.
struct Entry {
    mountpoint: PathBuf,
    control: MountControl,
    /// How the mount ended, once its thread is over.
    outcome: Option<Option<String>>,
    /// A take-over of this mount, if one was asked for.
    take_over: Option<TakeOver>,
}

/// A take-over of a read-only mount, as [`Mounts`] keeps it.
struct TakeOver {
    state: TakeOverState,
    /// Set to stop the take-over's thread: by Cancel while it waits, or by an unmount.
    stop: Arc<AtomicBool>,
}

impl Entry {
    fn new(mountpoint: PathBuf, control: MountControl) -> Self {
        Self {
            mountpoint,
            control,
            outcome: None,
            take_over: None,
        }
    }

    /// Whether a take-over of this mount is still running.
    fn is_taking_over(&self) -> bool {
        self.take_over
            .as_ref()
            .is_some_and(|t| !matches!(t.state, TakeOverState::Failed(_)))
    }

    /// Stops the take-over of this mount, if one runs. One still waiting is forgotten at
    /// once, so the mount reports it no more; one switching finishes on its own.
    fn stop_take_over(&mut self) {
        if let Some(take_over) = &self.take_over {
            take_over.stop.store(true, Ordering::Release);
            if take_over.state == TakeOverState::Waiting {
                self.take_over = None;
            }
        }
    }

    /// Whether `stop` belongs to this mount's take-over, rather than an earlier one.
    fn owns_take_over(&self, stop: &Arc<AtomicBool>) -> bool {
        self.take_over
            .as_ref()
            .is_some_and(|t| Arc::ptr_eq(&t.stop, stop))
    }

    fn report(&self, drive_id: [u8; 32]) -> MountReport {
        let phase = match (&self.outcome, self.control.phase()) {
            (Some(_), _) => MountPhase::Done,
            // Over, but not yet known how: still quitting, as far as anyone can tell.
            (None, MountPhase::Done) => MountPhase::Quitting,
            (None, phase) => phase,
        };
        MountReport {
            drive_id,
            mountpoint: self.mountpoint.clone(),
            phase,
            status: self.control.status(),
            failure: self.outcome.clone().flatten(),
            take_over: self.take_over.as_ref().map(|t| t.state.clone()),
        }
    }
}

type Entries = BTreeMap<[u8; 32], Entry>;

/// What [`Mounts`] and its threads share.
#[derive(Default)]
struct Table {
    entries: Mutex<Entries>,
    /// Signalled when a mount or a take-over's thread ends.
    ended: Condvar,
    /// How many take-overs' threads are still running. Changed only under the `entries`
    /// lock, so a wait on `ended` can't miss the last one ending.
    take_overs: AtomicUsize,
}

impl Table {
    fn reports(&self) -> Vec<MountReport> {
        lock(&self.entries)
            .iter()
            .map(|(id, entry)| entry.report(*id))
            .collect()
    }

    /// Waits until the mount of Drive `drive_id` is over, if there is one, and returns the
    /// table locked.
    fn wait_until_over(&self, drive_id: &[u8; 32]) -> MutexGuard<'_, Entries> {
        let mut entries = lock(&self.entries);
        while entries.get(drive_id).is_some_and(|e| e.outcome.is_none()) {
            entries = self
                .ended
                .wait(entries)
                .unwrap_or_else(PoisonError::into_inner);
        }
        entries
    }
}

/// Starts mounting `drive` and keeps the mount in `entries`, which is `table`'s, locked.
fn start_mount<A: MountAdapter, S: Storage + Send + Sync + 'static>(
    env: &Arc<MountEnv<A>>,
    table: &Arc<Table>,
    entries: &mut Entries,
    storage: Arc<S>,
    directory: Arc<dyn DriveDirectory>,
    drive: NamedDrive,
    options: MountOptions,
) -> Result<()> {
    let drive_id = drive.drive.id;
    if entries
        .get(&drive_id)
        .is_some_and(|e| e.outcome.is_none() || e.is_taking_over())
    {
        return Err(AlreadyMounted { drive: drive.name }.into());
    }
    let mountpoint = options.mountpoint.clone();
    // The front end words what happens from the status, so the events go unheard.
    let handle = super::start(env, storage, directory, drive, options, |_| {})?;
    entries.insert(drive_id, Entry::new(mountpoint, handle.control()));
    let table = Arc::clone(table);
    std::thread::Builder::new()
        .name("slashfs-mount-wait".to_string())
        .spawn(move || {
            let failure = handle.wait().err().map(|e| format!("{e:#}"));
            if let Some(entry) = lock(&table.entries).get_mut(&drive_id) {
                entry.outcome = Some(failure);
            }
            table.ended.notify_all();
        })
        .context("starting the mount's waiting thread")?;
    Ok(())
}

/// The Drives a Client has mounted, keyed by Drive ID.
pub struct Mounts<A> {
    env: Arc<MountEnv<A>>,
    table: Arc<Table>,
}

impl<A> std::fmt::Debug for Mounts<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mounts")
            .field("drives", &lock(&self.table.entries).len())
            .finish_non_exhaustive()
    }
}

impl<A: MountAdapter> Mounts<A> {
    /// No Drives mounted yet, on the platform `env` describes.
    #[must_use]
    pub fn new(env: Arc<MountEnv<A>>) -> Self {
        Self {
            env,
            table: Arc::default(),
        }
    }

    /// Starts mounting `drive`, as [`start`](super::start) does, and keeps the mount. A
    /// mount of this Drive that is over is replaced.
    ///
    /// # Errors
    ///
    /// Returns [`AlreadyMounted`] if a mount of this Drive is still running here, even if
    /// only to Commit what it has Pending, and another error if the mount can't start.
    /// Everything that goes wrong later is the mount's [`MountReport::failure`].
    pub fn mount<S: Storage + Send + Sync + 'static>(
        &self,
        storage: Arc<S>,
        directory: Arc<dyn DriveDirectory>,
        drive: NamedDrive,
        options: MountOptions,
    ) -> Result<()> {
        let mut entries = lock(&self.table.entries);
        start_mount(
            &self.env,
            &self.table,
            &mut entries,
            storage,
            directory,
            drive,
            options,
        )
    }

    /// Makes Drive `drive`, mounted read-only here, writable: asks the device holding the
    /// Writer Lease to hand it over, waits while that device Commits what it has Pending,
    /// then unmounts the read-only mount and mounts the Drive again with `options`, holding
    /// the lease, from the Head that device's last Commit made. It runs on a thread of its
    /// own, and the mount's [`MountReport::take_over`] says how it goes.
    ///
    /// The read-only mount keeps serving while the take-over waits, and
    /// [`cancel_take_over`](Self::cancel_take_over) stops the wait. If the other device
    /// stopped, its lease expires first, up to 2 minutes later. If the Drive can't mount
    /// again after all, the lease expires on its own.
    ///
    /// # Errors
    ///
    /// Returns [`NotReadOnly`] unless the Drive is mounted read-only here with nothing
    /// Pending and no take-over running, and another error if the thread can't start.
    pub fn take_over<S: Storage + Send + Sync + 'static>(
        &self,
        storage: Arc<S>,
        directory: Arc<dyn DriveDirectory>,
        drive: NamedDrive,
        options: MountOptions,
    ) -> Result<()> {
        let drive_id = drive.drive.id;
        let stop = Arc::new(AtomicBool::new(false));
        let mut entries = lock(&self.table.entries);
        let read_only = entries.get_mut(&drive_id).filter(|e| {
            let status = e.control.status();
            e.outcome.is_none()
                && !e.is_taking_over()
                && e.control.phase() == MountPhase::Serving
                && matches!(status.state, MountState::ReadOnly(_))
                && !status.busy()
        });
        let Some(entry) = read_only else {
            return Err(NotReadOnly { drive: drive.name }.into());
        };
        let read_only = entry.control.clone();
        entry.take_over = Some(TakeOver {
            state: TakeOverState::Waiting,
            stop: Arc::clone(&stop),
        });
        self.table.take_overs.fetch_add(1, Ordering::AcqRel);
        drop(entries);
        let run = TakeOverRun {
            env: Arc::clone(&self.env),
            table: Arc::clone(&self.table),
            read_only,
            stop: Arc::clone(&stop),
        };
        let started = std::thread::Builder::new()
            .name("slashfs-take-over".to_string())
            .spawn(move || run.run(storage, directory, drive, options));
        if let Err(error) = started {
            let mut entries = lock(&self.table.entries);
            self.table.take_overs.fetch_sub(1, Ordering::AcqRel);
            if let Some(entry) = entries.get_mut(&drive_id)
                && entry.owns_take_over(&stop)
            {
                entry.take_over = None;
            }
            return Err(error).context("starting the take-over's thread");
        }
        Ok(())
    }

    /// Stops the take-over of Drive `drive_id` while it still waits, within one
    /// [`LeaseConfig::poll`](slashfs_core::lease::LeaseConfig::poll). The Drive stays
    /// read-only. The request left behind lapses on its own, though a device that already
    /// saw it stays read-only (SPEC §5.6). Once the take-over is
    /// [`Switching`](TakeOverState::Switching), or if none runs, this does nothing.
    pub fn cancel_take_over(&self, drive_id: &[u8; 32]) {
        let mut entries = lock(&self.table.entries);
        if let Some(entry) = entries.get_mut(drive_id)
            && entry
                .take_over
                .as_ref()
                .is_some_and(|t| t.state == TakeOverState::Waiting)
        {
            entry.stop_take_over();
        }
    }

    /// Unmounts Drive `drive_id`, which then Commits what it has Pending, as
    /// [`MountControl::unmount`] does. A Drive not mounted here is left be.
    ///
    /// # Errors
    ///
    /// Returns an error if the unmount fails, for example because files are open on the
    /// Drive and `force` is off.
    pub fn unmount(&self, drive_id: &[u8; 32], force: bool) -> io::Result<()> {
        let control = lock(&self.table.entries).get_mut(drive_id).map(|e| {
            // The Drive is not to mount again for a take-over.
            e.stop_take_over();
            e.control.clone()
        });
        match control {
            Some(control) => control.unmount(force),
            None => Ok(()),
        }
    }

    /// Unmounts every Drive, and waits until each mount is over: with what it had Pending
    /// Committed, or given up on as its [`MountReport::failure`] says. Take-overs stop, and
    /// it waits until each has let go of a lease it got. A Drive that won't
    /// unmount is not waited for; the failure is logged by Drive tag, since the error names
    /// the mountpoint and so the Drive.
    pub fn unmount_all(&self, force: bool) {
        // Under the same lock, so a take-over either mounts its Drive before this and is
        // unmounted with the rest, or sees it is stopped and mounts nothing.
        let running: Vec<([u8; 32], MountControl)> = lock(&self.table.entries)
            .iter_mut()
            .filter_map(|(id, e)| {
                e.stop_take_over();
                e.outcome.is_none().then(|| (*id, e.control.clone()))
            })
            .collect();
        let mut waiting = Vec::with_capacity(running.len());
        for (id, control) in running {
            match control.unmount(force) {
                Ok(()) => waiting.push(id),
                Err(error) => tracing::warn!(
                    drive = super::drive_tag(&id),
                    kind = %error.kind(),
                    "a Drive could not be unmounted"
                ),
            }
        }
        let mut entries = lock(&self.table.entries);
        while self.table.take_overs.load(Ordering::Acquire) > 0
            || waiting
                .iter()
                .any(|id| entries.get(id).is_some_and(|e| e.outcome.is_none()))
        {
            entries = self
                .table
                .ended
                .wait(entries)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Gives up on what every mount still running has Pending once it is unmounted, instead
    /// of waiting for it to be Committed ("Quit Anyway"), as [`MountControl::discard`]
    /// does. A [`Mounts::unmount_all`] waiting for them then returns, and each mount's
    /// [`MountReport::failure`] says what was discarded. Call it only while unmounting
    /// every Drive: a mount still serving discards at its unmount too.
    pub fn discard_all(&self) {
        let running: Vec<MountControl> = lock(&self.table.entries)
            .values()
            .filter(|e| e.outcome.is_none())
            .map(|e| e.control.clone())
            .collect();
        for control in running {
            control.discard();
        }
    }

    /// Gives up on what every mount still running has Pending once `deadline` passes, as
    /// [`MountControl::quit_by`] does: at logout, when the platform allows only so long. A
    /// [`Mounts::unmount_all`] waiting for them returns soon after, and each mount's
    /// [`MountReport::failure`] says what ran out of time. Unlike
    /// [`discard_all`](Self::discard_all), it keeps each lost-Pending record, so the next
    /// start can tell the user what was lost.
    pub fn quit_all_by(&self, deadline: Instant) {
        let running: Vec<MountControl> = lock(&self.table.entries)
            .values()
            .filter(|e| e.outcome.is_none())
            .map(|e| e.control.clone())
            .collect();
        for control in running {
            control.quit_by(deadline);
        }
    }

    /// Force-unmounts every Drive on this device whose server is gone, as
    /// [`clear_dead_mounts`](super::clear_dead_mounts) does, and returns where each was.
    /// The Drives these mounts serve are left be.
    ///
    /// # Errors
    ///
    /// Returns an error if the mount table can't be read.
    pub fn clear_dead_mounts(&self) -> Result<Vec<PathBuf>> {
        super::clear_dead_mounts(&self.env)
    }

    /// Every mount kept, running or over, in Drive ID order.
    #[must_use]
    pub fn reports(&self) -> Vec<MountReport> {
        self.table.reports()
    }

    /// Calls `changed` with [`reports`](Self::reports) at once, then whenever they change,
    /// checking every `every`, on a thread of its own, until the [`MountWatch`] is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if the thread can't start.
    pub fn watch(
        &self,
        every: Duration,
        changed: impl Fn(Vec<MountReport>) + Send + 'static,
    ) -> Result<MountWatch> {
        let table = Arc::clone(&self.table);
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let thread = {
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("slashfs-mount-watch".to_string())
                .spawn(move || {
                    let mut last: Option<Vec<MountReport>> = None;
                    loop {
                        let reports = table.reports();
                        if last.as_ref() != Some(&reports) {
                            changed(reports.clone());
                            last = Some(reports);
                        }
                        let (stopped, wake) = &*stop;
                        let stopped = wake
                            .wait_timeout_while(lock(stopped), every, |stopped| !*stopped)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0;
                        if *stopped {
                            return;
                        }
                    }
                })
                .context("starting the mount watch's thread")?
        };
        Ok(MountWatch {
            stop,
            thread: Some(thread),
        })
    }
}

/// What a take-over's thread needs.
struct TakeOverRun<A> {
    env: Arc<MountEnv<A>>,
    table: Arc<Table>,
    /// The read-only mount it replaces.
    read_only: MountControl,
    stop: Arc<AtomicBool>,
}

/// How a take-over's thread ended, short of failing.
enum TakeOverEnd {
    /// The Drive mounts again, writable.
    Switched,
    /// Cancel or an unmount stopped it.
    Stopped,
}

impl<A: MountAdapter> TakeOverRun<A> {
    fn run<S: Storage + Send + Sync + 'static>(
        self,
        storage: Arc<S>,
        directory: Arc<dyn DriveDirectory>,
        drive: NamedDrive,
        options: MountOptions,
    ) {
        let drive_id = drive.drive.id;
        let lease = DriveLease::with_holder(Arc::clone(&directory), drive_id, options.holder);
        let ended = self.switch(&lease, storage, directory, drive, options);
        let mut entries = lock(&self.table.entries);
        self.table.take_overs.fetch_sub(1, Ordering::AcqRel);
        self.table.ended.notify_all();
        let Some(entry) = entries
            .get_mut(&drive_id)
            .filter(|e| e.owns_take_over(&self.stop))
        else {
            // A new mount, a newer take-over or a stop has the Drive now.
            return;
        };
        match ended {
            Ok(TakeOverEnd::Switched) => {}
            Ok(TakeOverEnd::Stopped) => entry.take_over = None,
            Err(error) => {
                if let Some(take_over) = &mut entry.take_over {
                    take_over.state = TakeOverState::Failed(format!("{error:#}"));
                }
            }
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Waits for the Writer Lease, then swaps the read-only mount for a writable one. It
    /// lets go of the lease again if it stops or fails once it holds it.
    fn switch<S: Storage + Send + Sync + 'static>(
        &self,
        lease: &dyn LeaseStore,
        storage: Arc<S>,
        directory: Arc<dyn DriveDirectory>,
        drive: NamedDrive,
        options: MountOptions,
    ) -> Result<TakeOverEnd> {
        let drive_id = drive.drive.id;
        let claim = lease::acquire_unless(
            lease,
            true,
            &self.env.timings.lease,
            |_| {},
            || self.stopped(),
        )
        .with_context(|| format!("claiming the Writer Lease of Drive {:?}", drive.name))?;
        let Some(claim) = claim else {
            // The other device may have handed the lease over since the last ask; it would
            // only lapse, with nobody writing meanwhile.
            release(lease);
            return Ok(TakeOverEnd::Stopped);
        };
        if !matches!(claim.status, LeaseStatus::Held { .. }) {
            bail!("the device holding the Writer Lease did not hand it over");
        }
        {
            let mut entries = lock(&self.table.entries);
            if self.stopped() {
                drop(entries);
                release(lease);
                return Ok(TakeOverEnd::Stopped);
            }
            if let Some(take_over) = entries
                .get_mut(&drive_id)
                .filter(|e| e.owns_take_over(&self.stop))
                .and_then(|e| e.take_over.as_mut())
            {
                take_over.state = TakeOverState::Switching;
            }
        }
        // Nothing is Pending on a read-only mount, so it is over at once. Files open on it
        // would only keep the Drive read-only, so they don't stop it.
        if let Err(error) = self.read_only.unmount(true) {
            release(lease);
            return Err(error).context("unmounting the read-only Drive");
        }
        let mut entries = self.table.wait_until_over(&drive_id);
        // Only an unmount stops it now; the Drive is not to mount again then.
        if self.stopped() {
            drop(entries);
            release(lease);
            return Ok(TakeOverEnd::Stopped);
        }
        let options = MountOptions {
            take_over: false,
            ..options
        };
        // The new mount claims the lease with the same holder, so it holds it at once.
        if let Some(entry) = entries.get_mut(&drive_id) {
            entry.take_over = None;
        }
        let mounted = start_mount(
            &self.env,
            &self.table,
            &mut entries,
            storage,
            directory,
            drive,
            options,
        );
        if let Err(error) = mounted {
            // Kept again, so the read-only mount that is over says why.
            if let Some(entry) = entries.get_mut(&drive_id) {
                entry.take_over = Some(TakeOver {
                    state: TakeOverState::Switching,
                    stop: Arc::clone(&self.stop),
                });
            }
            drop(entries);
            release(lease);
            return Err(error);
        }
        Ok(TakeOverEnd::Switched)
    }
}

/// Lets go of a lease a take-over holds but won't use. If that fails, it expires on its
/// own.
fn release(lease: &dyn LeaseStore) {
    if let Err(error) = lease.release() {
        tracing::warn!(
            error = %error,
            "a take-over could not let go of the Writer Lease; it expires on its own"
        );
    }
}

/// Watches [`Mounts`] until dropped. See [`Mounts::watch`].
pub struct MountWatch {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for MountWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountWatch").finish_non_exhaustive()
    }
}

impl Drop for MountWatch {
    fn drop(&mut self) {
        let (stopped, wake) = &*self.stop;
        *lock(stopped) = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != std::thread::current().id()
        {
            // A panic in the callback has nothing left to stop.
            let _ = thread.join();
        }
    }
}
