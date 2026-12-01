use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use slashfs_core::Storage;
use slashfs_core::coordinator::CoordinatorError;
use slashfs_core::view::{DriveView, Heard};

use super::{Timings, lock};
use crate::drives::{HeadDirectory, LiveConnection};
use crate::generations::{self, KeyOpener};

/// A mount's Live Sync thread. Dropping it stops the thread and waits for it
pub(super) struct Follower {
    stop: Arc<Stop>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Stop {
    stopped: Mutex<bool>,
    woken: Condvar,
}

impl Stop {
    fn is_set(&self) -> bool {
        *lock(&self.stopped)
    }

    /// Waits `delay`, or less if told to stop. Returns whether it was
    fn wait(&self, delay: Duration) -> bool {
        let guard = lock(&self.stopped);
        let (guard, _) = self
            .woken
            .wait_timeout_while(guard, delay, |stopped| !*stopped)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard
    }
}

impl Follower {
    /// `removed` is called once if the caller is removed from the Drive's Workspace, and the
    /// thread stops then
    pub(super) fn start<S: Storage + Send + Sync + 'static>(
        view: Arc<DriveView<S>>,
        directory: Arc<dyn HeadDirectory>,
        opener: KeyOpener,
        drive_id: [u8; 32],
        timings: &Timings,
        removed: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(Stop::default());
        let thread = {
            let (stop, timings) = (Arc::clone(&stop), *timings);
            std::thread::Builder::new()
                .name("slashfs-live-sync".to_string())
                .spawn(move || {
                    let drive = Followed {
                        view: &view,
                        directory: directory.as_ref(),
                        opener: &opener,
                        drive_id: &drive_id,
                    };
                    if run(&drive, &stop, &timings) == Ended::Removed {
                        removed();
                    }
                })
                .context("starting Live Sync's thread")?
        };
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        *lock(&self.stop.stopped) = true;
        self.stop.woken.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Followed<'a, S> {
    view: &'a DriveView<S>,
    directory: &'a dyn HeadDirectory,
    opener: &'a KeyOpener,
    drive_id: &'a [u8; 32],
}

impl<S: Storage + Send + Sync + 'static> Followed<'_, S> {
    fn take_generation(&self, generation: u32, needed: bool) -> Result<()> {
        let make = needed && self.opener.is_member();
        if !make && generation <= self.view.generation() {
            return Ok(());
        }
        let keys = generations::catch_up(self.directory, self.opener, self.drive_id)?;
        self.view.set_keys(&keys);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    Stopped,
    Removed,
}

fn run<S: Storage + Send + Sync + 'static>(
    drive: &Followed<'_, S>,
    stop: &Stop,
    timings: &Timings,
) -> Ended {
    let (view, directory, drive_id) = (drive.view, drive.directory, drive.drive_id);
    let mut delay = timings.live_retry;
    while !stop.is_set() {
        view.connecting();
        let mut heard = false;
        match directory.live_sync(drive_id) {
            Ok(mut connection) => {
                match follow(drive, connection.as_mut(), stop, timings, &mut heard) {
                    Ok(Ended::Removed) => return Ended::Removed,
                    Ok(Ended::Stopped) => {}
                    Err(error) => {
                        tracing::debug!(
                            error = format!("{error:#}"),
                            "Live Sync lost its connection; reconnecting"
                        );
                    }
                }
            }
            Err(error)
                if matches!(
                    error.downcast_ref::<CoordinatorError>(),
                    Some(CoordinatorError::DriveNotFound(_))
                ) =>
            {
                return Ended::Removed;
            }
            Err(error) => {
                tracing::debug!(
                    error = format!("{error:#}"),
                    "Live Sync could not connect; trying again"
                );
            }
        }
        if heard {
            delay = timings.live_retry;
        }
        if stop.wait(delay) {
            return Ended::Stopped;
        }
        if !heard {
            delay = (delay * 2).min(timings.live_max_retry);
        }
    }
    Ended::Stopped
}

fn follow<S: Storage + Send + Sync + 'static>(
    drive: &Followed<'_, S>,
    connection: &mut dyn LiveConnection,
    stop: &Stop,
    timings: &Timings,
    heard: &mut bool,
) -> Result<Ended> {
    let view = drive.view;
    while !stop.is_set() {
        if view.take_head_request() {
            connection.ask_current()?;
        }
        let Some(said) = connection.next(timings.live_poll)? else {
            continue;
        };
        *heard = true;
        if said == Heard::Removed {
            return Ok(Ended::Removed);
        }
        if let Heard::Generation { generation, needed } = said {
            if let Err(error) = drive.take_generation(generation, needed) {
                tracing::warn!(
                    error = format!("{error:#}"),
                    "could not take the Drive's new Drive Key Generation yet"
                );
            }
            continue;
        }
        if let Err(error) = view.follow(said) {
            tracing::warn!(
                error = %error,
                "could not show another writer's changes yet; trying again"
            );
            if stop.wait(timings.live_retry) {
                break;
            }
        }
    }
    Ok(Ended::Stopped)
}
