//! The Drives one Client keeps mounted at once, by Drive ID, as an app does (SPEC §5.8).
//!
//! [`Mounts`] starts each mount with [`start`](super::start) and keeps it until the next
//! mount of the same Drive replaces it, so a front end can still see how a mount ended. It
//! reports every mount as a [`MountReport`], at once with [`Mounts::reports`] or whenever
//! one changes with [`Mounts::watch`]. [`Mounts::unmount_all`] unmounts every Drive and
//! waits until each has Committed what it had Pending, as Quit does, unless
//! [`Mounts::discard_all`] gives up on it ("Quit Anyway") or the deadline
//! [`Mounts::quit_all_by`] sets passes, as at logout.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use slashfs_core::Storage;

use super::{
    AlreadyMounted, DriveStatus, MountAdapter, MountControl, MountEnv, MountOptions, MountPhase,
    lock,
};
use crate::drives::{DriveDirectory, NamedDrive};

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
}

/// One mount [`Mounts`] keeps.
struct Entry {
    mountpoint: PathBuf,
    control: MountControl,
    /// How the mount ended, once its thread is over.
    outcome: Option<Option<String>>,
}

impl Entry {
    fn new(mountpoint: PathBuf, control: MountControl) -> Self {
        Self {
            mountpoint,
            control,
            outcome: None,
        }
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
        }
    }
}

type Entries = BTreeMap<[u8; 32], Entry>;

/// What [`Mounts`] and its threads share.
#[derive(Default)]
struct Table {
    entries: Mutex<Entries>,
    /// Signalled when a mount ends.
    ended: Condvar,
}

impl Table {
    fn reports(&self) -> Vec<MountReport> {
        lock(&self.entries)
            .iter()
            .map(|(id, entry)| entry.report(*id))
            .collect()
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
    if entries.get(&drive_id).is_some_and(|e| e.outcome.is_none()) {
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

    /// Unmounts Drive `drive_id`, which then Commits what it has Pending, as
    /// [`MountControl::unmount`] does. A Drive not mounted here is left be.
    ///
    /// # Errors
    ///
    /// Returns an error if the unmount fails, for example because files are open on the
    /// Drive and `force` is off.
    pub fn unmount(&self, drive_id: &[u8; 32], force: bool) -> io::Result<()> {
        let control = lock(&self.table.entries)
            .get(drive_id)
            .map(|e| e.control.clone());
        match control {
            Some(control) => control.unmount(force),
            None => Ok(()),
        }
    }

    /// Unmounts every Drive, and waits until each mount is over: with what it had Pending
    /// Committed, or given up on as its [`MountReport::failure`] says. A Drive that won't
    /// unmount is not waited for; the failure is logged by Drive tag, since the error names
    /// the mountpoint and so the Drive.
    pub fn unmount_all(&self, force: bool) {
        let running: Vec<([u8; 32], MountControl)> = lock(&self.table.entries)
            .iter()
            .filter(|(_, e)| e.outcome.is_none())
            .map(|(id, e)| (*id, e.control.clone()))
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
        while waiting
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
