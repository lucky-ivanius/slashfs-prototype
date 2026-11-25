//! Live Sync for a mount (SPEC §5.6): a thread that keeps a connection to the Drive's
//! Durable Object and has the mount's view follow every Head it hears of.
//!
//! The connection's first word is what the Head is now, so a mount that lost it reconnects
//! and reads the Head again, and misses no move made meanwhile. Reconnecting waits
//! [`Timings::live_retry`] at first, twice as long after each failure in a row, up to
//! [`Timings::live_max_retry`]. When the view asks for the Head, after each of its Commits,
//! the thread asks the Durable Object.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result};
use slashfs_core::Storage;
use slashfs_core::view::DriveView;

use super::{Timings, lock};
use crate::drives::{DriveDirectory, LiveConnection};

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
    /// Starts following Drive `drive_id`'s Head into `view`.
    pub(super) fn start<S: Storage + Send + Sync + 'static>(
        view: Arc<DriveView<S>>,
        directory: Arc<dyn DriveDirectory>,
        drive_id: [u8; 32],
        timings: &Timings,
    ) -> Result<Self> {
        let stop = Arc::new(Stop::default());
        let thread = {
            let (stop, timings) = (Arc::clone(&stop), *timings);
            std::thread::Builder::new()
                .name("slashfs-live-sync".to_string())
                .spawn(move || run(&view, directory.as_ref(), &drive_id, &stop, &timings))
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

/// Connects, follows what the connection hears until it is lost, and connects again, until
/// told to stop.
fn run<S: Storage + Send + Sync + 'static>(
    view: &DriveView<S>,
    directory: &dyn DriveDirectory,
    drive_id: &[u8; 32],
    stop: &Stop,
    timings: &Timings,
) {
    let mut delay = timings.live_retry;
    while !stop.is_set() {
        view.connecting();
        let mut heard = false;
        match directory.live_sync(drive_id) {
            Ok(mut connection) => {
                if let Err(error) = follow(view, connection.as_mut(), stop, timings, &mut heard) {
                    tracing::debug!(
                        error = format!("{error:#}"),
                        "Live Sync lost its connection; reconnecting"
                    );
                }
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
            return;
        }
        if !heard {
            delay = (delay * 2).min(timings.live_max_retry);
        }
    }
}

/// Has `view` follow what `connection` hears, until it is lost or the thread is told to
/// stop. Sets `heard` once anything comes.
fn follow<S: Storage + Send + Sync + 'static>(
    view: &DriveView<S>,
    connection: &mut dyn LiveConnection,
    stop: &Stop,
    timings: &Timings,
    heard: &mut bool,
) -> Result<()> {
    while !stop.is_set() {
        if view.take_head_request() {
            connection.ask_current()?;
        }
        let Some(said) = connection.next(timings.live_poll)? else {
            continue;
        };
        *heard = true;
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
    Ok(())
}
