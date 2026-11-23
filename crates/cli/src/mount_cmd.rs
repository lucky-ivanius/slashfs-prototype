//! `slashfs mount`, `slashfs unmount` and `slashfs status` (issues #6 and #9, ADR-0001):
//! the terminal's side of [`slashfs_client::mount`].
//!
//! `mount` mounts the Drive and serves it in the foreground until it is unmounted, by
//! `slashfs unmount`, `umount`, Finder's Eject button, or Ctrl-C here. Once the Drive is
//! unmounted, the mount Commits everything still Pending before it exits, and `unmount`
//! waits for that. A second Ctrl-C gives up on what is Pending. This module turns the
//! mount's events into messages on stderr, and its errors into ones that name `slashfs`
//! commands.
//!
//! The Drive is named: its Head comes from the Coordinator and its Drive Key from the
//! Keychain's Master Key (issue #8). One Mac at a time writes to a Drive: the one holding
//! its Writer Lease (issue #12, SPEC §5.6). With `--take-over`, `mount` asks the Mac
//! holding it to hand it over, and waits; Ctrl-C stops waiting.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow, ensure};
use slashfs_client::Network;
use slashfs_client::macos;
use slashfs_client::mount::{
    self, AlreadyMounted, Cancelled, ChangesLost, LossReason, MountControl, MountEvent,
    MountOptions, MountPhase, NotAnswering, ServerStopped, StoppedWithPending,
};
use slashfs_client::network::Access;
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::drives;
use crate::keychain::Keychain;
use crate::status::{self, human_bytes, human_duration};

/// Mounts the Drive called `name` as of its Head and serves it until it is unmounted,
/// then Commits whatever is still Pending. The Head comes from the Coordinator and the Drive
/// Key from the Keychain's Master Key. A Drive with no Commit yet mounts empty.
///
/// The mount is read-write if this Mac gets the Drive's Writer Lease, and read-only if
/// another Mac holds it. With `take_over`, it waits for that Mac to hand the lease over.
///
/// # Errors
///
/// Returns an error if the name is not valid, the mountpoint is not an empty folder or
/// already has something mounted on it, the Drive is already mounted on this Mac, the
/// user is not signed in or has no such Drive, the Coordinator or 0G cannot be reached, the
/// mount fails, the server stops while mounted, or changes could not be Committed before
/// quitting.
pub fn mount(
    name: &str,
    mountpoint: Option<PathBuf>,
    network: Network,
    take_over: bool,
) -> Result<()> {
    drives::check_name(name)?;
    let env = Arc::new(macos::mount_env()?);
    let mountpoint = match mountpoint {
        Some(path) => path,
        None => mount::default_mountpoint(name)
            .map_err(|_| anyhow!("HOME is not set; pass a mountpoint"))?,
    };
    // Check the mountpoint first: it needs nothing from the network.
    let mountpoint = mount::prepare_mountpoint(&env.adapter, &mountpoint)?;

    let (directory, keys) = drives::signed_in(network)?;
    let target = drives::open(&directory, &keys, name)?;
    // The mount checks again, but this way nothing connects to 0G for nothing.
    if mount::is_mounted_here(&env, &target.drive.id) {
        return Err(already_mounted(name));
    }
    let store = slashfs_client::network::connect(network, Access::Write(Keychain::shared()))?;
    // Before mounting: a signal that killed the process once the Drive is mounted would
    // leave a hard mount on a dead server.
    let signals = Signals::listen()?;
    let options = MountOptions {
        take_over,
        ..MountOptions::new(&mountpoint)
    };
    let handle = mount::start(
        &env,
        Arc::new(store),
        Arc::new(directory),
        target,
        options,
        report(name, env.timings.lease.renew_every),
    )?;
    signals.forward_to(handle.control(), mountpoint)?;
    handle.wait().map_err(|e| explain(name, e))
}

/// The process's Ctrl-C and SIGTERM, listened for.
struct Signals {
    runtime: tokio::runtime::Runtime,
    interrupt: Signal,
    terminate: Signal,
}

impl Signals {
    /// Starts listening, so neither signal kills the process from now on.
    fn listen() -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("listening for Ctrl-C")?;
        let entered = runtime.enter();
        let interrupt = signal(SignalKind::interrupt()).context("listening for Ctrl-C")?;
        let terminate = signal(SignalKind::terminate()).context("listening for SIGTERM")?;
        drop(entered);
        Ok(Self {
            runtime,
            interrupt,
            terminate,
        })
    }

    /// From now on, on a thread of its own, turns each signal into what it asks of the
    /// mount: Ctrl-C stops a take-over that is waiting, unmounts the Drive, and then gives
    /// up on what is Pending. SIGTERM only stops or unmounts.
    fn forward_to(self, control: MountControl, mountpoint: PathBuf) -> Result<()> {
        let Self {
            runtime,
            mut interrupt,
            mut terminate,
        } = self;
        std::thread::Builder::new()
            .name("slashfs-signals".to_string())
            .spawn(move || {
                runtime.block_on(async move {
                    loop {
                        let ctrl_c = tokio::select! {
                            _ = interrupt.recv() => true,
                            _ = terminate.recv() => false,
                        };
                        on_signal(&control, &mountpoint, ctrl_c);
                    }
                });
            })
            .context("listening for Ctrl-C")?;
        Ok(())
    }
}

/// What a Ctrl-C (or, if not `ctrl_c`, a SIGTERM) asks of the mount now.
fn on_signal(control: &MountControl, mountpoint: &Path, ctrl_c: bool) {
    match control.phase() {
        MountPhase::Starting => control.cancel(),
        MountPhase::Serving => {
            if let Err(e) = control.unmount(false) {
                eprintln!(
                    "slashfs: could not unmount ({e}). Close files open on the Drive, or run \
                     `slashfs unmount --force {}`.",
                    mountpoint.display()
                );
            }
        }
        MountPhase::Quitting if ctrl_c => control.discard(),
        MountPhase::Quitting | MountPhase::Done => {}
    }
}

/// Tells the user, on stderr, what happens to the mount of Drive `name`, which renews its
/// Writer Lease every `renew_every`.
fn report(name: &str, renew_every: Duration) -> impl Fn(MountEvent) + Send + Sync + 'static {
    let name = name.to_string();
    move |event| match event {
        MountEvent::DeadMountCleared { mountpoint } => eprintln!(
            "slashfs: Drive {name:?} was still mounted at {} from a server that stopped; \
             unmounted it first.",
            mountpoint.display()
        ),
        MountEvent::TakeOverWaiting { lease_expires_in } => eprintln!(
            "slashfs: asked the Mac writing to Drive {name:?} to hand it over. It Commits what \
             it has Pending first, which can take a minute. If that Mac has stopped, its \
             Writer Lease runs out in {}. Press Ctrl-C to stop waiting.",
            human_duration(lease_expires_in)
        ),
        MountEvent::TookOver => {
            eprintln!("slashfs: this Mac holds the Writer Lease of Drive {name:?} now.");
        }
        MountEvent::HeldElsewhere { lease_expires_in } => eprintln!(
            "slashfs: Drive {name:?} is open for writing on another Mac, so it mounts \
             read-only here, as it is now. To write here, unmount it and run `slashfs mount \
             --take-over {}`. If the other mount stopped without unmounting, its Writer Lease \
             runs out in {}.",
            drives::shell_word(&name),
            human_duration(lease_expires_in)
        ),
        MountEvent::Mounted {
            mountpoint,
            read_only: true,
        } => eprintln!(
            "slashfs: mounted Drive {name:?} read-only at {}. Unmount with `slashfs unmount` \
             or Ctrl-C.",
            mountpoint.display()
        ),
        MountEvent::Mounted {
            mountpoint,
            read_only: false,
        } => eprintln!(
            "slashfs: mounted Drive {name:?} at {}. Saved files are Committed to 0G a few \
             seconds after the last change. Unmount with `slashfs unmount` or Ctrl-C.",
            mountpoint.display()
        ),
        MountEvent::HandingOver => eprintln!(
            "slashfs: another Mac is taking Drive {name:?} over. This mount is read-only from \
             now on; Committing what is Pending first..."
        ),
        MountEvent::HandedOver => eprintln!(
            "slashfs: everything saved here is Committed, and the other Mac writes to Drive \
             {name:?} now. This mount stays read-only; unmount it when you are done."
        ),
        MountEvent::LeaseLost => eprintln!(
            "slashfs: another Mac took Drive {name:?} over while this one could not renew its \
             Writer Lease, so this mount is read-only now. What is still Pending here can't be \
             Committed."
        ),
        MountEvent::RenewFailed { why } => eprintln!(
            "slashfs: could not renew the Writer Lease of Drive {name:?} ({why}); trying again \
             in {}.",
            human_duration(renew_every)
        ),
        MountEvent::Unmounted { mountpoint } => {
            eprintln!(
                "slashfs: Drive {name:?} unmounted from {}",
                mountpoint.display()
            );
        }
        MountEvent::Committing {
            pending_bytes,
            last_error,
        } => {
            let why = last_error
                .map(|e| format!(" The last try failed ({e}); trying again."))
                .unwrap_or_default();
            eprintln!(
                "slashfs: Committing {} still Pending before quitting. Press Ctrl-C to quit \
                 without it.{why}",
                human_bytes(pending_bytes)
            );
        }
        MountEvent::AllCommitted => eprintln!("slashfs: everything saved is Committed."),
        MountEvent::LeaseKept { why } => drives::warn_lease_kept(&name, &anyhow!(why)),
    }
}

/// `err` from the mount of Drive `name`, in the words the CLI uses.
fn explain(name: &str, err: anyhow::Error) -> anyhow::Error {
    if let Some(lost) = err.downcast_ref::<ChangesLost>() {
        return match &lost.reason {
            LossReason::Discarded => anyhow!(
                "quit with {} of saved changes not Committed; they are lost",
                human_bytes(lost.pending_bytes)
            ),
            reason => anyhow!(
                "{} could not be Committed ({reason}), so they are lost",
                lost_changes(lost.pending_bytes)
            ),
        };
    }
    if let Some(stopped) = err.downcast_ref::<ServerStopped>() {
        return anyhow!(
            "the NFS server failed ({}); force-unmount {} with `slashfs unmount --force`",
            stopped.why,
            stopped.mountpoint.display()
        );
    }
    if err.downcast_ref::<AlreadyMounted>().is_some() {
        return already_mounted(name);
    }
    if err.downcast_ref::<Cancelled>().is_some() {
        return anyhow!("stopped waiting for Drive {name:?}; it is not mounted");
    }
    err
}

fn already_mounted(name: &str) -> anyhow::Error {
    anyhow!("Drive {name:?} is already mounted on this Mac; see `slashfs status`")
}

/// How `pending_bytes` of lost changes are named.
fn lost_changes(pending_bytes: u64) -> String {
    match pending_bytes {
        0 => "changes to file names or folders".to_string(),
        n => format!("{} of saved changes", human_bytes(n)),
    }
}

/// Unmounts the Drive at `mountpoint`, or every mounted Drive when it is `None`, and waits
/// until each has Committed what it had Pending.
///
/// # Errors
///
/// Returns an error if no Drive is mounted there (or at all), the unmount fails, for
/// example because files are open on the Drive and `force` is off, or the Drive's server
/// stopped with changes not Committed.
pub fn unmount(mountpoint: Option<PathBuf>, force: bool) -> Result<()> {
    let env = macos::mount_env()?;
    let targets = match mountpoint {
        Some(path) => vec![
            mount::find_mounted(&env, &path)?
                .with_context(|| format!("no slashfs Drive is mounted at {}", path.display()))?,
        ],
        None => {
            let mounted = mount::mounted_drives(&env)?;
            ensure!(!mounted.is_empty(), "no slashfs Drive is mounted");
            mounted
        }
    };
    for target in targets {
        mount::unmount(&env, &target, force, |status| {
            eprintln!(
                "slashfs: waiting for {} still Pending on Drive {:?} to be Committed...",
                human_bytes(status.pending_bytes),
                status.drive
            );
        })
        .map_err(|e| {
            if let Some(stopped) = e.downcast_ref::<StoppedWithPending>() {
                return anyhow!(
                    "the server of Drive {:?} stopped with {} not Committed",
                    stopped.drive,
                    human_bytes(stopped.pending_bytes)
                );
            }
            if e.downcast_ref::<NotAnswering>().is_some() {
                return e.context("run `slashfs status` to see whether it is still Committing");
            }
            e
        })?;
        eprintln!("slashfs: unmounted {}", target.mountpoint.display());
    }
    Ok(())
}

/// Shows, for every mounted Drive, how much is Pending and when it last Committed. Needs
/// no sign-in: it asks the mounts on this Mac.
///
/// # Errors
///
/// Returns an error if the mount table cannot be read.
pub fn status() -> Result<()> {
    let env = macos::mount_env()?;
    let mounted = mount::mounted_drives(&env)?;
    if mounted.is_empty() {
        println!("No slashfs Drive is mounted.");
        return Ok(());
    }
    let now = SystemTime::now();
    for target in mounted {
        match mount::query(&env, &target) {
            Ok(Some(drive)) => print!("{}", status::describe(&drive, &target.mountpoint, now)),
            _ => println!(
                "A Drive at {} is mounted, but its server is not answering. If it stopped, \
                 unmount it with `slashfs unmount --force {}`.",
                target.mountpoint.display(),
                target.mountpoint.display()
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_discarded_quit_says_how_much_was_lost() {
        let err = ChangesLost {
            pending_bytes: 3 * 1024 * 1024,
            reason: LossReason::Discarded,
        };

        let shown = explain("Drive", err.into()).to_string();

        assert_eq!(
            shown,
            "quit with 3.0 MiB of saved changes not Committed; they are lost"
        );
    }

    #[test]
    fn changes_that_could_not_be_committed_say_why() {
        let err = ChangesLost {
            pending_bytes: 0,
            reason: LossReason::Blocked("another Commit moved the Drive's Head".to_string()),
        };

        let shown = explain("Drive", err.into()).to_string();

        assert_eq!(
            shown,
            "changes to file names or folders could not be Committed (another Commit moved \
             the Drive's Head), so they are lost"
        );
    }

    #[test]
    fn a_drive_already_mounted_points_to_status() {
        let err = AlreadyMounted {
            drive: "Drive".to_string(),
        };

        let shown = explain("Drive", err.into()).to_string();

        assert!(shown.contains("see `slashfs status`"), "{shown}");
    }
}
