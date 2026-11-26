//! Live Sync for a mount (SPEC §5.6): a thread that keeps a connection to the Drive's
//! Durable Object and has the mount's view follow every Head it hears of.
//!
//! The connection's first word is what the Head is now, so a mount that lost it reconnects
//! and reads the Head again, and misses no move made meanwhile. Reconnecting waits
//! [`Timings::live_retry`] at first, twice as long after each failure in a row, up to
//! [`Timings::live_max_retry`]. When the view asks for the Head, after each of its Commits,
//! the thread asks the Durable Object.
//!
//! The Durable Object also says the Drive's Drive Key Generation (ADR-0017). When it needs a
//! new one, a Member's mount makes it ([`generations::catch_up`]); when there is a newer one
//! than the view's, the mount fetches it. Either way the view seals with the newest keys
//! from then on.
//!
//! When it says the caller was removed from the Drive's Workspace, or refuses to connect as
//! if the Drive didn't exist, the thread tells the mount and stops.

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

/// A mount's Live Sync thread, which has its view follow the Drive's Head. Dropping it stops the thread and waits for it.
pub(super) struct Follower {
    stop: Arc<Stop>,
    thread: Option<JoinHandle<()>>,
}

/// Tells the thread to stop, waking it from a wait.
#[derive(Default)]
struct Stop {
    stopped: Mutex<bool>,
    woken: Condvar,
}

impl Stop {
    fn is_set(&self) -> bool {
        *lock(&self.stopped)
    }

    /// Waits `delay`, or less if told to stop. Returns whether it was.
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
    /// Starts following Drive `drive_id`'s Head and keys into `view`. `opener` opens the
    /// Drive's keys. `removed` is called once if the caller is removed from the Drive's
    /// Workspace, and the thread stops then.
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
            // The thread catches nothing, but has nothing to clean up if it panicked.
            let _ = thread.join();
        }
    }
}

/// What one Live Sync thread follows: a mount's view of a Drive, and where its keys come
/// from.
struct Followed<'a, S> {
    view: &'a DriveView<S>,
    directory: &'a dyn HeadDirectory,
    opener: &'a KeyOpener,
    drive_id: &'a [u8; 32],
}

impl<S: Storage + Send + Sync + 'static> Followed<'_, S> {
    /// Takes the newest keys when the Drive has a newer generation than the view, making it
    /// first if the Drive needs one and this is a Member's mount.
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

/// Why Live Sync's thread stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// It was told to.
    Stopped,
    /// The caller was removed from the Drive's Workspace.
    Removed,
}

/// Connects, follows what the connection hears until it is lost, and connects again, until
/// told to stop or the caller is removed.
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
            // The Coordinator answers so once the caller no longer reaches the Drive, as when
            // a removal happened while the connection was down.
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
        // A connection that said something worked, so the next try waits the least. One
        // that didn't, or failed to open, waits twice as long as the last.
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

/// Has the view follow what `connection` hears, until it is lost, the thread is told to
/// stop, or the caller is removed. Sets `heard` once anything comes.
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
            // A Commit sealed with old keys is refused and sealed again, so a failure here
            // loses nothing; the next connection says the generation again.
            if let Err(error) = drive.take_generation(generation, needed) {
                tracing::warn!(
                    error = format!("{error:#}"),
                    "could not take the Drive's new Drive Key Generation yet"
                );
            }
            continue;
        }
        if let Err(error) = view.follow(said) {
            // The view asks for the Head again; give 0G a moment first.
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
