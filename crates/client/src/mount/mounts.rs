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
use crate::drives::{HeadDirectory, NamedDrive};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountReport {
    pub drive_id: [u8; 32],
    pub mountpoint: PathBuf,
    pub phase: MountPhase,
    pub status: DriveStatus,
    /// Why the mount failed, once it is over. `None` while it runs and after an unmount
    pub failure: Option<String>,
}

struct Entry {
    mountpoint: PathBuf,
    control: MountControl,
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

#[derive(Default)]
struct Table {
    entries: Mutex<Entries>,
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

fn start_mount<A: MountAdapter, S: Storage + Send + Sync + 'static>(
    env: &Arc<MountEnv<A>>,
    table: &Arc<Table>,
    entries: &mut Entries,
    storage: Arc<S>,
    directory: Arc<dyn HeadDirectory>,
    drive: NamedDrive,
    options: MountOptions,
) -> Result<()> {
    let drive_id = drive.drive.id;
    if entries.get(&drive_id).is_some_and(|e| e.outcome.is_none()) {
        return Err(AlreadyMounted { drive: drive.name }.into());
    }
    let mountpoint = options.mountpoint.clone();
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
    #[must_use]
    pub fn new(env: Arc<MountEnv<A>>) -> Self {
        Self {
            env,
            table: Arc::default(),
        }
    }

    /// Fails with [`AlreadyMounted`] while a mount of this Drive still runs here, even if only to
    /// Commit what is Pending. Later failures go to [`MountReport::failure`]
    pub fn mount<S: Storage + Send + Sync + 'static>(
        &self,
        storage: Arc<S>,
        directory: Arc<dyn HeadDirectory>,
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

    pub fn unmount(&self, drive_id: &[u8; 32], force: bool) -> io::Result<()> {
        let control = lock(&self.table.entries)
            .get(drive_id)
            .map(|e| e.control.clone());
        match control {
            Some(control) => control.unmount(force),
            None => Ok(()),
        }
    }

    /// Unmounts every Drive and blocks until each mount has Committed what was Pending or given it
    /// up. A Drive that won't unmount is logged and not waited for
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

    /// Gives up what every running mount has Pending once it is unmounted, so a waiting
    /// [`unmount_all`](Self::unmount_all) returns. Call it only while unmounting every Drive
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

    /// Gives up what every running mount has Pending once `deadline` passes. Unlike
    /// [`discard_all`](Self::discard_all), it keeps each lost-Pending record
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

    pub fn clear_dead_mounts(&self) -> Result<Vec<PathBuf>> {
        super::clear_dead_mounts(&self.env)
    }

    #[must_use]
    pub fn reports(&self) -> Vec<MountReport> {
        self.table.reports()
    }

    /// Calls `changed` with the reports at once and then on each change, checking every `every` on
    /// its own thread until the [`MountWatch`] is dropped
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
            let _ = thread.join();
        }
    }
}
