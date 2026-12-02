use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, ensure};
use slashfs_client::Network;
use slashfs_client::agents::{self, AgentConnection};
use slashfs_client::drives::{self, HeadDirectory, NamedDrive, check_name};
#[cfg(target_os = "linux")]
use slashfs_client::linux::{self as platform, FuseUnavailable};
#[cfg(target_os = "macos")]
use slashfs_client::macos as platform;
use slashfs_client::mount::{
    self, AlreadyMounted, Cancelled, ChangesLost, LossReason, MountControl, MountEvent,
    MountOptions, MountPhase, NotAnswering, ServerStopped, StoppedWithPending,
};
use slashfs_client::network::{Access, Services};
use slashfs_client::sign_in::SignedIn;
use slashfs_core::coordinator::DriveAccess;
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::signed_in;
use crate::status::{self, human_bytes};
use crate::ui::say;

#[cfg(target_os = "macos")]
const HERE: &str = "this Mac";
#[cfg(target_os = "linux")]
const HERE: &str = "this machine";

#[cfg(target_os = "macos")]
const SERVER: &str = "the NFS server";
#[cfg(target_os = "linux")]
const SERVER: &str = "the FUSE file system";

/// Mounts the Drive and blocks until it is unmounted, then Commits whatever is still Pending
pub fn mount(
    name: &str,
    workspace: Option<&str>,
    mountpoint: Option<PathBuf>,
    network: Network,
) -> Result<()> {
    check_name(name)?;
    let env = Arc::new(platform::mount_env()?);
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
    if mount::is_mounted_here(&env, &target.drive.id) {
        return Err(already_mounted(name));
    }
    let read_only = target.access == DriveAccess::ReadOnly;
    let store = slashfs_client::network::connect(network, access)?;
    let signals = Signals::listen()?;
    let handle = mount::start(
        &env,
        Arc::new(store),
        directory,
        target,
        MountOptions {
            network: Some(network),
            ..MountOptions::new(&mountpoint)
        },
        report(name, network, read_only),
    )?;
    signals.forward_to(handle.control(), mountpoint)?;
    handle.wait().map_err(|e| explain(name, e))
}

fn open_drive(
    network: Network,
    workspace: Option<&str>,
    name: &str,
) -> Result<(Arc<dyn HeadDirectory>, NamedDrive, Access)> {
    let signed_in = signed_in::resolve();
    #[cfg(target_os = "linux")]
    let signed_in = signed_in.map_err(sandbox::no_secret_store);
    let signed_in = signed_in?;
    let access = signed_in.access();
    match signed_in {
        SignedIn::Agent(token) => {
            let connection = AgentConnection::connect(&Services::for_network(network)?, &token)?;
            let target = agents::open(&connection, &token, name)
                .with_context(|| format!("signing in to {} as an Agent", network.label()))?;
            if let Some(wanted) = workspace {
                ensure!(
                    target.workspace_id == wanted,
                    "this Agent's Drive {name:?} is in Workspace {}, not {wanted}",
                    target.workspace_id
                );
            }
            Ok((Arc::new(connection), target, access))
        }
        SignedIn::Account(secrets) => {
            let (directory, keys) = drives::signed_in(network, secrets)?;
            let target = drives::open_in(&directory, &keys, workspace, name)?;
            Ok((Arc::new(directory), target, access))
        }
    }
}

struct Signals {
    runtime: tokio::runtime::Runtime,
    interrupt: Signal,
    terminate: Signal,
}

impl Signals {
    /// Starts listening, so neither signal kills the process from now on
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

    /// Ctrl-C stops a starting mount, unmounts, then gives up on Pending. SIGTERM only stops or
    /// unmounts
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

fn report(
    name: &str,
    network: Network,
    read_only: bool,
) -> impl Fn(MountEvent) + Send + Sync + 'static {
    let name = name.to_string();
    let network = network.label();
    move |event| match event {
        MountEvent::DeadMountCleared { mountpoint } => say!(
            "slashfs: Drive {name:?} was still mounted at {} from a server that stopped; \
             unmounted it first.",
            mountpoint.display()
        ),
        MountEvent::Mounted { mountpoint } if read_only => say!(
            "slashfs: mounted Drive {name:?} from {network} at {}, read-only: this Agent may \
             only read it. Unmount with `slashfs unmount` or Ctrl-C.",
            mountpoint.display()
        ),
        MountEvent::Mounted { mountpoint } => say!(
            "slashfs: mounted Drive {name:?} from {network} at {}. Saved files are Committed \
             to 0G a few seconds after the last change. Unmount with `slashfs unmount` or \
             Ctrl-C.",
            mountpoint.display()
        ),
        MountEvent::Unmounted { mountpoint } => {
            say!(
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
            say!(
                "slashfs: Committing {} still Pending before quitting. Press Ctrl-C to quit \
                 without it.{why}",
                human_bytes(pending_bytes)
            );
        }
        MountEvent::AllCommitted => say!("slashfs: everything saved is Committed."),
        MountEvent::Removed { mountpoint } => eprintln!(
            "slashfs: you were removed from the Workspace of Drive {name:?}, so it was \
             unmounted from {} and its keys forgotten. Changes not yet Committed are lost.",
            mountpoint.display()
        ),
    }
}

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

fn lost_changes(pending_bytes: u64) -> String {
    match pending_bytes {
        0 => "changes to file names or folders".to_string(),
        n => format!("{} of saved changes", human_bytes(n)),
    }
}

#[cfg(target_os = "linux")]
mod sandbox {
    use anyhow::{Error, Result, anyhow};
    use slashfs_client::agents::{AGENT_TOKEN_ENV, AgentToken};
    use slashfs_client::linux::{self, FuseUnavailable, Missing};
    use slashfs_client::sign_in::NoSecretStore;

    /// Checks for an Agent token, FUSE and CA certificates, without touching the network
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

    /// On Linux, an account can't sign in, since there is no secret store yet
    pub fn no_secret_store(err: Error) -> Error {
        if err.downcast_ref::<NoSecretStore>().is_some() {
            return no_token();
        }
        err
    }

    pub fn no_token() -> Error {
        anyhow!(
            "set {AGENT_TOKEN_ENV} to the Agent's token to mount its Drives; on Linux, slashfs \
             signs in only as an Agent. An Admin makes Agents, and their tokens, in the \
             slashfs app"
        )
    }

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

/// Unmounts the Drive at `mountpoint`, or every mounted Drive, and waits until each has
/// Committed what it had Pending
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
        let network = mount::query(&env, &target)
            .ok()
            .flatten()
            .and_then(|status| status.network);
        mount::unmount(&env, &target, force, |status| {
            say!(
                "slashfs: waiting for {} still Pending on Drive {:?} to be Committed to {}...",
                human_bytes(status.pending_bytes),
                status.drive,
                status.network.map_or("0G", Network::label),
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
        match network {
            Some(network) => say!(
                "slashfs: unmounted {} ({})",
                target.mountpoint.display(),
                network.label()
            ),
            None => say!("slashfs: unmounted {}", target.mountpoint.display()),
        }
    }
    Ok(())
}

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
