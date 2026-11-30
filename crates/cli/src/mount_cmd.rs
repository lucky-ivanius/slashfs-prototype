//! `slashfs mount`, `slashfs unmount` and `slashfs status` (issues #6, #9 and #85): the
//! terminal's side of [`slashfs_client::mount`], over loopback NFS on macOS (ADR-0001) and
//! FUSE on Linux.
//!
//! `mount` mounts the Drive and serves it in the foreground until it is unmounted, by
//! `slashfs unmount`, `umount`, Finder's Eject button, or Ctrl-C here. Once the Drive is
//! unmounted, the mount Commits everything still Pending before it exits, and `unmount`
//! waits for that. A second Ctrl-C gives up on what is Pending. This module turns the
//! mount's events into messages on stderr, and its errors into ones that name `slashfs`
//! commands, or, when FUSE can't mount, say what the machine is missing.
//!
//! The Drive is named: its Head comes from the Coordinator and its Drive Key from the
//! Keychain's Master Key (issue #8) or the Agent token. Several Macs and sandboxes may mount
//! and write to one Drive at once (SPEC §5.6).
//!
//! With `SLASHFS_AGENT_TOKEN` set, `mount` signs in as that Agent instead (ADR-0018): it
//! touches no Keychain, keeps the token in RAM, and mounts only the Agent's Drives, a
//! read-only Agent's read-only. On Linux the token is the only way to sign in.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, ensure};
use slashfs_client::Network;
use slashfs_client::agents::{self, AgentConnection, AgentToken};
use slashfs_client::drives::{HeadDirectory, NamedDrive, check_name};
#[cfg(target_os = "linux")]
use slashfs_client::linux::{self as platform, FuseUnavailable};
#[cfg(target_os = "macos")]
use slashfs_client::macos as platform;
use slashfs_client::mount::{
    self, AlreadyMounted, Cancelled, ChangesLost, LossReason, MountControl, MountEvent,
    MountOptions, MountPhase, NotAnswering, ServerStopped, StoppedWithPending,
};
use slashfs_client::network::{Access, Services};
use slashfs_core::coordinator::DriveAccess;
use tokio::signal::unix::{Signal, SignalKind, signal};

#[cfg(target_os = "macos")]
use crate::drives;
#[cfg(target_os = "macos")]
use crate::keychain::Keychain;
use crate::status::{self, human_bytes};

/// This device, as messages name it.
#[cfg(target_os = "macos")]
const HERE: &str = "this Mac";
#[cfg(target_os = "linux")]
const HERE: &str = "this machine";

/// What serves a mounted Drive, as messages name it.
#[cfg(target_os = "macos")]
const SERVER: &str = "the NFS server";
#[cfg(target_os = "linux")]
const SERVER: &str = "the FUSE file system";

/// Mounts the Drive called `name` as of its Head and serves it until it is unmounted,
/// then Commits whatever is still Pending. The Head comes from the Coordinator and the Drive
/// Key from the Keychain's Master Key or the Agent token. A Drive with no Commit yet mounts
/// empty. Others may write to the Drive at the same time; Live Sync shows what they Commit.
///
/// # Errors
///
/// Returns an error if the name is not valid, the mountpoint is not an empty folder or
/// already has something mounted on it, the Drive is already mounted on this device, the
/// user is not signed in or has no such Drive, the Coordinator or 0G cannot be reached, the
/// mount fails (on Linux, saying what FUSE is missing), the server stops while mounted, or
/// changes could not be Committed before quitting.
pub fn mount(
    name: &str,
    workspace: Option<&str>,
    mountpoint: Option<PathBuf>,
    network: Network,
) -> Result<()> {
    check_name(name)?;
    let env = Arc::new(platform::mount_env()?);
    // A mountpoint given, and what the sandbox lacks, are checked first: that needs nothing
    // from the network.
    let given = mountpoint
        .map(|path| mount::prepare_mountpoint(&env.adapter, &path))
        .transpose()?;
    #[cfg(target_os = "linux")]
    sandbox::check()?;

    let (directory, target, access) = open_drive(network, workspace, name)?;
    let mountpoint = match given {
        Some(path) => path,
        None => {
            let path = mount::default_mountpoint(&target)
                .context("choosing where to mount the Drive; pass a mountpoint")?;
            mount::prepare_mountpoint(&env.adapter, &path)?
        }
    };
    // The mount checks again, but this way nothing connects to 0G for nothing.
    if mount::is_mounted_here(&env, &target.drive.id) {
        return Err(already_mounted(name));
    }
    let read_only = target.access == DriveAccess::ReadOnly;
    let store = slashfs_client::network::connect(network, access)?;
    // Before mounting: a signal that killed the process once the Drive is mounted would
    // leave a hard mount on a dead server.
    let signals = Signals::listen()?;
    let handle = mount::start(
        &env,
        Arc::new(store),
        directory,
        target,
        MountOptions::new(&mountpoint),
        report(name, read_only),
    )?;
    signals.forward_to(handle.control(), mountpoint)?;
    handle.wait().map_err(|e| explain(name, e))
}

/// The Drive called `name`, in `workspace` if it is given, with the Coordinator connection
/// that keeps its Head and how 0G is reached: as the Agent in `SLASHFS_AGENT_TOKEN` if it is
/// set, and otherwise, on macOS, as the user signed in with the Keychain.
fn open_drive(
    network: Network,
    workspace: Option<&str>,
    name: &str,
) -> Result<(Arc<dyn HeadDirectory>, NamedDrive, Access)> {
    let Some(token) = AgentToken::from_env()? else {
        return open_signed_in(network, workspace, name);
    };
    let connection = AgentConnection::connect(&Services::for_network(network)?, &token)?;
    let target = agents::open(&connection, &token, name)
        .with_context(|| format!("signing in to {} as an Agent", network.label()))?;
    // An Agent's Drives are all in one Workspace, which it knows by ID only.
    if let Some(wanted) = workspace {
        ensure!(
            target.workspace_id == wanted,
            "this Agent's Drive {name:?} is in Workspace {}, not {wanted}",
            target.workspace_id
        );
    }
    Ok((Arc::new(connection), target, Access::Agent(token)))
}

/// The Drive called `name` of the user signed in with `slashfs login`.
#[cfg(target_os = "macos")]
fn open_signed_in(
    network: Network,
    workspace: Option<&str>,
    name: &str,
) -> Result<(Arc<dyn HeadDirectory>, NamedDrive, Access)> {
    let (directory, keys) = drives::signed_in(network)?;
    let target = drives::open_in(&directory, &keys, workspace, name)?;
    Ok((
        Arc::new(directory),
        target,
        Access::Write(Keychain::shared()),
    ))
}

/// On Linux only Agents sign in, so without a token there is nobody to mount as.
#[cfg(target_os = "linux")]
fn open_signed_in(
    _network: Network,
    _workspace: Option<&str>,
    _name: &str,
) -> Result<(Arc<dyn HeadDirectory>, NamedDrive, Access)> {
    Err(sandbox::no_token())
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
    /// mount: Ctrl-C stops a mount that is starting, unmounts the Drive, and then gives up on
    /// what is Pending. SIGTERM only stops or unmounts.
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

/// Tells the user, on stderr, what happens to the mount of Drive `name`.
fn report(name: &str, read_only: bool) -> impl Fn(MountEvent) + Send + Sync + 'static {
    let name = name.to_string();
    move |event| match event {
        MountEvent::DeadMountCleared { mountpoint } => eprintln!(
            "slashfs: Drive {name:?} was still mounted at {} from a server that stopped; \
             unmounted it first.",
            mountpoint.display()
        ),
        MountEvent::Mounted { mountpoint } if read_only => eprintln!(
            "slashfs: mounted Drive {name:?} at {}, read-only: this Agent may only read it. \
             Unmount with `slashfs unmount` or Ctrl-C.",
            mountpoint.display()
        ),
        MountEvent::Mounted { mountpoint } => eprintln!(
            "slashfs: mounted Drive {name:?} at {}. Saved files are Committed to 0G a few \
             seconds after the last change. Unmount with `slashfs unmount` or Ctrl-C.",
            mountpoint.display()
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
        MountEvent::Removed { mountpoint } => eprintln!(
            "slashfs: you were removed from the Workspace of Drive {name:?}, so it was \
             unmounted from {} and its keys forgotten. Changes not yet Committed are lost.",
            mountpoint.display()
        ),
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
            "{SERVER} failed ({}); force-unmount {} with `slashfs unmount --force`",
            stopped.why,
            stopped.mountpoint.display()
        );
    }
    #[cfg(target_os = "linux")]
    if let Some(unavailable) = err.downcast_ref::<FuseUnavailable>() {
        return sandbox::no_fuse(unavailable);
    }
    if err.downcast_ref::<AlreadyMounted>().is_some() {
        return already_mounted(name);
    }
    if err.downcast_ref::<Cancelled>().is_some() {
        return anyhow!("stopped mounting Drive {name:?}; it is not mounted");
    }
    err
}

fn already_mounted(name: &str) -> anyhow::Error {
    anyhow!("Drive {name:?} is already mounted on {HERE}; see `slashfs status`")
}

/// How `pending_bytes` of lost changes are named.
fn lost_changes(pending_bytes: u64) -> String {
    match pending_bytes {
        0 => "changes to file names or folders".to_string(),
        n => format!("{} of saved changes", human_bytes(n)),
    }
}

/// What the Linux CLI checks of the sandbox before it signs in, and how it words what is
/// missing.
#[cfg(target_os = "linux")]
mod sandbox {
    use anyhow::{Error, Result, anyhow};
    use slashfs_client::agents::{AGENT_TOKEN_ENV, AgentToken};
    use slashfs_client::linux::{self, FuseUnavailable, Missing};

    /// Checks, in order, for an Agent token, for FUSE and for CA certificates, none of
    /// which needs the network.
    pub fn check() -> Result<()> {
        if AgentToken::from_env()?.is_none() {
            return Err(no_token());
        }
        linux::check_fuse().map_err(|e| no_fuse(&e))?;
        linux::check_ca_certificates().map_err(|e| {
            anyhow!(
                "{e}, so it can't reach the Coordinator or 0G. Install the ca-certificates \
                 package, or set SSL_CERT_FILE to a file of CA certificates"
            )
        })
    }

    /// There is no Agent token to sign in with.
    pub fn no_token() -> Error {
        anyhow!(
            "set {AGENT_TOKEN_ENV} to the Agent's token to mount its Drives; on Linux, slashfs \
             signs in only as an Agent. An Admin makes Agents, and their tokens, in the \
             slashfs app"
        )
    }

    /// What to do when FUSE can't mount here.
    pub fn no_fuse(unavailable: &FuseUnavailable) -> anyhow::Error {
        const DOCKER: &str = "In Docker, run the container with `--device /dev/fuse --cap-add \
                              SYS_ADMIN`";
        let why = unavailable
            .source
            .as_ref()
            .map(|e| format!(" ({e})"))
            .unwrap_or_default();
        match unavailable.missing {
            Missing::Device => anyhow!(
                "can't mount: FUSE is not available here, as there is no /dev/fuse. {DOCKER}; \
                 elsewhere, use a sandbox that offers FUSE, or load the kernel's fuse module"
            ),
            Missing::DeviceAccess => anyhow!(
                "can't mount: /dev/fuse can't be opened{why}. {DOCKER}, or let this user open \
                 /dev/fuse"
            ),
            Missing::Helper => anyhow!(
                "can't mount: as a user other than root, mounting needs fusermount3. Install the \
                 fuse3 package{why}"
            ),
            Missing::Permission => anyhow!(
                "can't mount: this sandbox doesn't allow FUSE mounts{why}. {DOCKER}, and on a host \
                 with AppArmor add `--security-opt apparmor=unconfined`"
            ),
        }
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
    let env = platform::mount_env()?;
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
/// no sign-in: it asks the mounts on this device.
///
/// # Errors
///
/// Returns an error if the mount table cannot be read.
pub fn status() -> Result<()> {
    let env = platform::mount_env()?;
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
    fn changes_that_ran_out_of_time_say_why() {
        let err = ChangesLost {
            pending_bytes: 0,
            reason: LossReason::OutOfTime(Some("the network is down".to_string())),
        };

        let shown = explain("Drive", err.into()).to_string();

        assert_eq!(
            shown,
            "changes to file names or folders could not be Committed (there was no time left \
             to finish; the last try failed: the network is down), so they are lost"
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_machine_without_fuse_is_told_how_docker_gives_it() {
        let err = FuseUnavailable {
            missing: slashfs_client::linux::Missing::Device,
            source: None,
        };

        let shown = explain("Drive", anyhow::Error::from(err).context("mounting")).to_string();

        assert!(shown.contains("there is no /dev/fuse"), "{shown}");
        assert!(
            shown.contains("--device /dev/fuse --cap-add SYS_ADMIN"),
            "{shown}"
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
