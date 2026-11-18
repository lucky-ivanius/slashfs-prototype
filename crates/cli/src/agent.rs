//! The launchd agent (issue #13): `slashfs agent install`, `slashfs agent uninstall`, and
//! the hidden `slashfs agent run` that launchd starts.
//!
//! `install` writes one job per Drive to `~/Library/LaunchAgents` and loads it into the
//! user's GUI session. From then on launchd runs `slashfs agent run` whenever the user logs
//! in, which mounts the Drive at `~/slashfs/<Drive name>` with the Master Key from the
//! Keychain. The job names the Drive only by its ID, so no Drive name is written to it.
//!
//! - **Kept healthy.** launchd restarts the client if it stops with a failure or is killed,
//!   but not after a clean unmount (`slashfs unmount`, or Eject in Finder). A killed client
//!   leaves its Drive mounted from a dead server; the restart force-unmounts that first.
//!   The agent keeps its Writer Lease holder ID in the Keychain, so a restart gets back the
//!   lease its killed run held at once and mounts read-write again (ADR-0012).
//! - **Logout and shutdown.** launchd sends SIGTERM. The mount unmounts, forcibly if files
//!   are still open, and Commits what is Pending within [`QUIT_DEADLINE`], before launchd's
//!   [`EXIT_TIMEOUT`] runs out. From SIGTERM on, a small record says how much is at stake.
//!   If the Commit fails, runs out of time, or is killed, the record is still there at the
//!   next start, which tells the user that those changes are lost. The record holds a byte
//!   count, never Drive content or a name. A run that gives up on its changes says so in a
//!   notification at once too, and exits cleanly, so launchd does not mount again a Drive
//!   that was unmounted on purpose.
//!
//! `uninstall` unloads every slashfs job (each Commits what is Pending and unmounts as at
//! logout), deletes the job files, the holder IDs and the records, and says if a Drive
//! stopped before its changes were Committed.
//!
//! The agent's stderr goes nowhere: the job sets no log file, because messages name Drives
//! and nothing slashfs writes may (SPEC §10). What the user must see goes to a macOS
//! notification instead.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use slashfs_client::Network;
use slashfs_client::network::{CLERK_CLIENT_ID_ENV, CLERK_ISSUER_ENV, RELAYER_URL_ENV};
use slashfs_core::lease::LeaseHolder;

use crate::drives;
use crate::keychain::ERR_SEC_ITEM_NOT_FOUND;
use crate::mount_cmd::{self, ChangesLost, QuitRecord, Terminated};
use crate::network_arg::NetworkArg;

/// Every slashfs job's label starts with this. The rest is the Drive's tag.
pub const LABEL_PREFIX: &str = "com.slashfs.agent.";

/// How long launchd waits after SIGTERM before it kills the client. macOS may allow less
/// at shutdown.
pub const EXIT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a mount told to quit by launchd keeps trying to Commit what is Pending. It
/// leaves time, within [`EXIT_TIMEOUT`], to let go of the Writer Lease and warn the user.
pub const QUIT_DEADLINE: Duration = Duration::from_secs(45);

/// The environment overrides a job keeps, so the agent signs in where `install` did.
const KEPT_ENV: [&str; 3] = [RELAYER_URL_ENV, CLERK_ISSUER_ENV, CLERK_CLIENT_ID_ENV];

/// How long a notification may take to show before it is given up on.
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// The label of the job that mounts Drive `drive_id`.
pub fn label(drive_id: &[u8; 32]) -> String {
    format!("{LABEL_PREFIX}{}", mount_cmd::drive_tag(drive_id))
}

/// One launchd job: mount one Drive whenever the user logs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// The Drive to mount.
    pub drive_id: [u8; 32],
    /// The network it is on.
    pub network: Network,
    /// The `slashfs` binary launchd runs.
    pub program: PathBuf,
    /// Environment variables the job sets, as `(name, value)`.
    pub environment: Vec<(String, String)>,
}

impl Job {
    /// The job for Drive `drive_id` on `network`, run by this `slashfs` binary, with this
    /// process's sign-in overrides.
    ///
    /// # Errors
    ///
    /// Returns an error if the path of this binary cannot be found.
    pub fn for_this_binary(drive_id: [u8; 32], network: Network) -> Result<Self> {
        // As invoked, not resolved: a Homebrew symlink keeps working after an upgrade.
        let program = std::env::current_exe().context("finding the slashfs binary")?;
        let environment = KEPT_ENV
            .iter()
            .filter_map(|name| Some(((*name).to_string(), std::env::var(name).ok()?)))
            .collect();
        Ok(Self {
            drive_id,
            network,
            program,
            environment,
        })
    }

    /// The job's launchd label.
    pub fn label(&self) -> String {
        label(&self.drive_id)
    }

    /// The job as a launchd property list.
    ///
    /// # Errors
    ///
    /// Returns an error if the binary's path is not UTF-8.
    pub fn plist(&self) -> Result<String> {
        let program = self
            .program
            .to_str()
            .context("the slashfs binary's path is not UTF-8, so launchd can't run it")?;
        let network = NetworkArg::from(self.network)
            .to_possible_value()
            .context("the network has no name")?;
        let drive_id = hex(&self.drive_id);
        let arguments: String = [program, "agent", "run", "--network", network.get_name()]
            .iter()
            .chain([&drive_id.as_str()])
            .map(|arg| format!("\t\t<string>{}</string>\n", xml_escape(arg)))
            .collect();
        let environment = if self.environment.is_empty() {
            String::new()
        } else {
            let pairs: String = self
                .environment
                .iter()
                .map(|(name, value)| {
                    format!(
                        "\t\t<key>{}</key>\n\t\t<string>{}</string>\n",
                        xml_escape(name),
                        xml_escape(value)
                    )
                })
                .collect();
            format!("\t<key>EnvironmentVariables</key>\n\t<dict>\n{pairs}\t</dict>\n")
        };
        // RunAtLoad mounts at login. KeepAlive restarts it only after a failure, a crash or
        // a kill, so a Drive the user unmounts stays unmounted until the next login.
        // Interactive, because it answers the file calls of the apps in front of the user.
        // No StandardOutPath or StandardErrorPath: nothing slashfs logs goes to a file.
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
{arguments}	</array>
{environment}	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>LimitLoadToSessionType</key>
	<string>Aqua</string>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>ExitTimeOut</key>
	<integer>{exit_timeout}</integer>
</dict>
</plist>
"#,
            label = xml_escape(&self.label()),
            exit_timeout = EXIT_TIMEOUT.as_secs(),
        ))
    }
}

/// `text` with the characters XML gives a meaning escaped.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// `bytes` in lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The Drive ID `text` spells in hex.
fn parse_drive_id(text: &str) -> Result<[u8; 32]> {
    let malformed = || anyhow::anyhow!("{text:?} is not a Drive ID");
    if text.len() != 64 || !text.is_ascii() {
        return Err(malformed());
    }
    let mut id = [0u8; 32];
    for (byte, pair) in id.iter_mut().zip(text.as_bytes().chunks(2)) {
        let pair = std::str::from_utf8(pair).map_err(|_| malformed())?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| malformed())?;
    }
    Ok(id)
}

/// The user's launchd session, which loads and unloads jobs.
pub trait Launchd {
    /// Loads the job in `plist` and starts it.
    ///
    /// # Errors
    ///
    /// Returns an error if launchd refuses the job.
    fn bootstrap(&self, plist: &Path) -> Result<()>;

    /// Stops the job `label`, waiting for it to quit, and unloads it. A job that is not
    /// loaded is not an error.
    ///
    /// # Errors
    ///
    /// Returns an error if launchd fails to unload it.
    fn bootout(&self, label: &str) -> Result<()>;
}

/// The logged-in user's GUI session (`gui/<uid>`), through `launchctl`.
pub struct LaunchCtl;

/// `launchctl`'s exit status for a job that is not loaded (`ESRCH`).
const NOT_LOADED: i32 = 3;

impl LaunchCtl {
    fn domain() -> String {
        // SAFETY: getuid has no preconditions and cannot fail.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    fn run(args: &[&std::ffi::OsStr]) -> Result<std::process::Output> {
        Command::new("/bin/launchctl")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .context("running launchctl")
    }
}

impl Launchd for LaunchCtl {
    fn bootstrap(&self, plist: &Path) -> Result<()> {
        let domain = Self::domain();
        let output = Self::run(&["bootstrap".as_ref(), domain.as_ref(), plist.as_os_str()])?;
        if !output.status.success() {
            bail!(
                "launchctl could not load the agent ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    }

    fn bootout(&self, label: &str) -> Result<()> {
        let target = format!("{}/{label}", Self::domain());
        let output = Self::run(&["bootout".as_ref(), target.as_ref()])?;
        if output.status.success() || output.status.code() == Some(NOT_LOADED) {
            return Ok(());
        }
        bail!(
            "launchctl could not stop the agent ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
}

/// Where each job keeps its Writer Lease holder ID (ADR-0012).
pub trait HolderStore {
    /// The holder ID of job `label`, made and kept the first time it is asked for.
    ///
    /// # Errors
    ///
    /// Returns an error if the store fails.
    fn holder(&self, label: &str) -> Result<LeaseHolder>;

    /// Deletes the holder ID of job `label`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns an error if the store fails.
    fn forget(&self, label: &str) -> Result<()>;
}

/// Holder IDs in the macOS Keychain, one generic password per job.
pub struct KeychainHolders;

impl KeychainHolders {
    /// The Keychain service the holder IDs are kept under.
    pub const SERVICE: &str = "com.slashfs.agent-lease-holder";
}

impl HolderStore for KeychainHolders {
    fn holder(&self, label: &str) -> Result<LeaseHolder> {
        use security_framework::passwords::{get_generic_password, set_generic_password};
        match get_generic_password(Self::SERVICE, label) {
            Ok(bytes) => {
                if let Ok(bytes) = <[u8; 32]>::try_from(bytes) {
                    return Ok(LeaseHolder::from_bytes(bytes));
                }
                // A damaged ID only costs the lease it held; make a new one below.
            }
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => {}
            Err(e) => {
                return Err(e).context("reading the agent's Writer Lease holder ID");
            }
        }
        let holder = LeaseHolder::generate();
        set_generic_password(Self::SERVICE, label, holder.as_bytes())
            .context("saving the agent's Writer Lease holder ID to the Keychain")?;
        Ok(holder)
    }

    fn forget(&self, label: &str) -> Result<()> {
        match security_framework::passwords::delete_generic_password(Self::SERVICE, label) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
            Err(e) => Err(e).context("deleting the agent's Writer Lease holder ID"),
        }
    }
}

/// A job's record of a quit that still had changes to Commit (see the module docs).
pub struct PendingRecord {
    path: PathBuf,
}

/// What a [`PendingRecord`] file holds.
#[derive(Serialize, Deserialize)]
struct PendingNote {
    /// The Pending bytes of file content when the mount started to quit.
    pending_bytes: u64,
}

impl PendingRecord {
    /// The record of job `label`, in `dir`.
    pub fn in_dir(dir: &Path, label: &str) -> Self {
        Self {
            path: dir.join(format!("{label}.pending")),
        }
    }

    /// The Pending bytes the last run quit with and did not Commit, if it did. Deletes the
    /// record, so each loss is reported once.
    ///
    /// # Errors
    ///
    /// Returns an error if the record exists but cannot be read or deleted.
    pub fn take(&self) -> Result<Option<u64>> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", self.path.display())),
        };
        self.delete()?;
        // A damaged record still says that something was lost.
        Ok(Some(
            serde_json::from_slice::<PendingNote>(&bytes).map_or(0, |u| u.pending_bytes),
        ))
    }

    fn delete(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {}", self.path.display())),
        }
    }
}

impl QuitRecord for PendingRecord {
    fn quitting(&self, pending_bytes: u64) {
        let write = || -> Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("making {}", dir.display()))?;
            }
            let record = serde_json::to_vec(&PendingNote { pending_bytes })?;
            std::fs::write(&self.path, record)
                .with_context(|| format!("writing {}", self.path.display()))
        };
        if let Err(e) = write() {
            eprintln!(
                "slashfs: could not note what is still Pending ({e:#}); if this quit is cut \
                 short, the next login can't say what was lost"
            );
        }
    }

    fn committed(&self) {
        if let Err(e) = self.delete() {
            eprintln!("slashfs: {e:#}");
        }
    }
}

/// Where the user's launchd jobs live.
fn launch_agents_dir() -> Result<PathBuf> {
    Ok(home()?.join("Library").join("LaunchAgents"))
}

/// Where the jobs keep their [`PendingRecord`]s.
fn state_dir() -> Result<PathBuf> {
    Ok(home()?
        .join("Library")
        .join("Application Support")
        .join("slashfs")
        .join("agent"))
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

/// Writes `job` to `dir` and loads it, replacing a job already loaded for its Drive.
/// Returns the job file's path.
///
/// # Errors
///
/// Returns an error if the job file can't be written or launchd refuses it. Nothing is
/// left installed then.
pub fn install(dir: &Path, launchd: &dyn Launchd, job: &Job) -> Result<PathBuf> {
    let label = job.label();
    let plist = job.plist()?;
    // A reinstall replaces the running agent, which Commits and unmounts first.
    launchd.bootout(&label)?;
    std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    let path = dir.join(format!("{label}.plist"));
    std::fs::write(&path, plist).with_context(|| format!("writing {}", path.display()))?;
    if let Err(e) = launchd.bootstrap(&path) {
        // Nothing to undo if it is already gone.
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// A job [`uninstall`] removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    /// The job's label.
    pub label: String,
    /// The Pending bytes its Drive quit with and could not Commit, if it could not.
    pub lost: Option<u64>,
}

/// Unloads every slashfs job in `dir`, waiting for each to Commit and unmount, and deletes
/// its job file, its holder ID and its record in `state`. Returns the jobs removed.
///
/// # Errors
///
/// Returns an error if `dir` can't be read, or a job can't be unloaded or deleted. The
/// other jobs are removed all the same.
pub fn uninstall(
    dir: &Path,
    state: &Path,
    launchd: &dyn Launchd,
    holders: &dyn HolderStore,
) -> Result<Vec<Removed>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    let mut labels: Vec<String> = entries
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            let label = name.strip_suffix(".plist")?;
            label.starts_with(LABEL_PREFIX).then(|| label.to_string())
        })
        .collect();
    labels.sort();
    let remove = |label: &str| -> Result<Removed> {
        launchd.bootout(label)?;
        holders.forget(label)?;
        // Read after the job has quit: it is there if its last Commit did not land.
        let lost = PendingRecord::in_dir(state, label).take()?;
        // Last: the job file is how the next uninstall finds what is left if this fails.
        let path = dir.join(format!("{label}.plist"));
        std::fs::remove_file(&path).with_context(|| format!("deleting {}", path.display()))?;
        Ok(Removed {
            label: label.to_string(),
            lost,
        })
    };
    let mut removed = Vec::with_capacity(labels.len());
    let mut failed = None;
    for label in &labels {
        match remove(label) {
            Ok(job) => removed.push(job),
            Err(e) => {
                failed.get_or_insert(e.context(format!("removing the agent {label}")));
            }
        }
    }
    // Only if empty: a record of another job stays.
    let _ = std::fs::remove_dir(state);
    if let Some(parent) = state.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    match failed {
        Some(e) => Err(e),
        None => Ok(removed),
    }
}

/// `slashfs agent install`: mounts Drive `name` whenever the user logs in, starting now.
///
/// # Errors
///
/// Returns an error if the user is not signed in, has no such Drive, or launchd refuses
/// the job.
pub fn cmd_install(name: &str, network: Network) -> Result<()> {
    let target = drives::open_signed_in(network, name)?;
    let job = Job::for_this_binary(target.drive.id, network)?;
    let mountpoint = mount_cmd::default_mountpoint(name)?;
    // Stopped first, so a mount it finds is not this agent's own.
    LaunchCtl.bootout(&job.label())?;
    let already = mount_cmd::is_mounted_here(&target.drive.id);
    install(&launch_agents_dir()?, &LaunchCtl, &job)?;
    if already {
        eprintln!(
            "slashfs: Drive {name:?} is mounted by `slashfs mount` now, so the agent leaves it \
             be. It mounts the Drive at {} from your next login on.",
            mountpoint.display()
        );
    } else {
        eprintln!(
            "slashfs: Drive {name:?} mounts at {} now, and whenever you log in. Remove the \
             agent with `slashfs agent uninstall`.",
            mountpoint.display()
        );
    }
    Ok(())
}

/// `slashfs agent uninstall`: removes every slashfs agent, unmounting their Drives once
/// what they have Pending is Committed.
///
/// # Errors
///
/// Returns an error if a job can't be unloaded or deleted.
pub fn cmd_uninstall() -> Result<()> {
    eprintln!("slashfs: stopping the agent; its Drives Commit what is Pending and unmount...");
    let removed = uninstall(
        &launch_agents_dir()?,
        &state_dir()?,
        &LaunchCtl,
        &KeychainHolders,
    )?;
    if removed.is_empty() {
        eprintln!("slashfs: no slashfs agent is installed.");
        return Ok(());
    }
    // The job names no Drive, so the loss is told by how much, not where.
    for lost in removed.iter().filter_map(|job| job.lost) {
        eprintln!(
            "slashfs: a Drive stopped before everything was Committed: {} are lost.",
            mount_cmd::lost_changes(lost)
        );
    }
    eprintln!("slashfs: removed the agent. No Drive mounts at login now.");
    Ok(())
}

/// `slashfs agent run`: what launchd runs. Mounts the Drive with ID `drive_id` and serves
/// it until it is unmounted or launchd stops it.
///
/// # Errors
///
/// Returns an error, so launchd starts it again, if the Drive can't be mounted, its
/// server fails, or a SIGTERM stopped it. Changes that could not be Committed after the
/// Drive was unmounted on purpose are told to the user instead.
pub fn cmd_run(drive_id: &str, network: Network) -> Result<()> {
    let drive_id = parse_drive_id(drive_id)?;
    let label = label(&drive_id);
    let (directory, keys) = drives::signed_in(network)?;
    let target = drives::open_by_id(&directory, &keys, &drive_id)?;
    let record = PendingRecord::in_dir(&state_dir()?, &label);
    match record.take() {
        Ok(Some(bytes)) => warn(&lost_last_time(&target.name, bytes)),
        Ok(None) => {}
        Err(e) => eprintln!("slashfs: {e:#}"),
    }
    let holder = KeychainHolders.holder(&label)?;
    let Err(e) = mount_cmd::mount_for_agent(directory, &target, network, holder, &record) else {
        return Ok(());
    };
    // A SIGTERM ends the run with an error, so launchd starts it again if it came from a
    // stray `kill`. At logout, shutdown or uninstall launchd starts nothing.
    let terminated = e.downcast_ref::<Terminated>().is_some();
    if let Some(lost) = e.downcast_ref::<ChangesLost>() {
        warn(&format!("Drive {:?}: {lost}.", target.name));
        if !terminated {
            // Told now, so the next start need not tell it again. A notification at
            // logout may never show, so a SIGTERM run keeps its record.
            if let Err(e) = record.delete() {
                eprintln!("slashfs: {e:#}");
            }
            // The Drive was unmounted on purpose, so launchd must not mount it again
            // before the next login: what failed was its last Commit, not the mount.
            return Ok(());
        }
    }
    Err(e)
}

/// What the agent tells the user at its next start when its last run quit before
/// Committing `pending_bytes`.
fn lost_last_time(name: &str, pending_bytes: u64) -> String {
    let what = mount_cmd::lost_changes(pending_bytes);
    format!(
        "When slashfs last stopped, {what} on Drive {name:?} had not been Committed, so they \
         are lost."
    )
}

/// Tells the user `message` in a macOS notification, and on stderr.
fn warn(message: &str) {
    eprintln!("slashfs: {message}");
    // The message is passed as an argument, never as script text.
    let child = Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 1 of argv) with title \"slashfs\"",
            "-e",
            "end run",
            message,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return;
    };
    let give_up = Instant::now() + NOTIFY_TIMEOUT;
    while Instant::now() < give_up {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // A notification that hangs at logout must not hold the quit up.
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use serde_json::Value;

    use super::*;

    const DRIVE: [u8; 32] = [0xab; 32];

    fn job() -> Job {
        Job {
            drive_id: DRIVE,
            network: Network::Galileo,
            program: PathBuf::from("/opt/homebrew/bin/slashfs"),
            environment: Vec::new(),
        }
    }

    /// The job file as macOS's own parser reads it.
    fn parsed(job: &Job) -> Value {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("job.plist");
        std::fs::write(&path, job.plist().unwrap()).unwrap();
        let output = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[test]
    fn the_job_mounts_the_drive_by_id_at_login_and_names_no_drive() {
        let plist = parsed(&job());

        assert_eq!(plist["Label"], "com.slashfs.agent.abababab");
        assert_eq!(
            plist["ProgramArguments"],
            serde_json::json!([
                "/opt/homebrew/bin/slashfs",
                "agent",
                "run",
                "--network",
                "galileo",
                "abababababababababababababababababababababababababababababababab"
            ])
        );
        assert_eq!(plist["RunAtLoad"], true);
        assert_eq!(plist["LimitLoadToSessionType"], "Aqua");
    }

    #[test]
    fn the_job_restarts_only_after_a_failure_and_has_a_minute_to_quit() {
        let plist = parsed(&job());

        assert_eq!(
            plist["KeepAlive"],
            serde_json::json!({ "SuccessfulExit": false })
        );
        assert_eq!(plist["ExitTimeOut"], 60);
    }

    #[test]
    fn the_job_writes_no_log_file() {
        let plist = parsed(&job());

        assert!(plist.get("StandardOutPath").is_none());
        assert!(plist.get("StandardErrorPath").is_none());
    }

    #[test]
    fn the_job_keeps_the_sign_in_overrides_and_survives_odd_characters() {
        let job = Job {
            program: PathBuf::from("/Users/a & b/<bin>/slashfs"),
            environment: vec![(
                RELAYER_URL_ENV.to_string(),
                "http://127.0.0.1:8787/?a=1&b=\"2\"".to_string(),
            )],
            ..job()
        };

        let plist = parsed(&job);

        assert_eq!(plist["ProgramArguments"][0], "/Users/a & b/<bin>/slashfs");
        assert_eq!(
            plist["EnvironmentVariables"],
            serde_json::json!({ "SLASHFS_RELAYER_URL": "http://127.0.0.1:8787/?a=1&b=\"2\"" })
        );
    }

    #[test]
    fn a_drive_id_reads_back_from_the_job_arguments() {
        let id: [u8; 32] = std::array::from_fn(|i| u8::try_from(i * 7).unwrap());

        assert_eq!(parse_drive_id(&hex(&id)).unwrap(), id);
        assert!(parse_drive_id("abc").is_err());
        assert!(parse_drive_id(&"zz".repeat(32)).is_err());
    }

    /// launchd, as far as `install` and `uninstall` see it.
    #[derive(Default)]
    struct FakeLaunchd {
        /// What happened, in order: `bootstrap <file name>` or `bootout <label>`.
        calls: RefCell<Vec<String>>,
        refuse: bool,
    }

    impl Launchd for FakeLaunchd {
        fn bootstrap(&self, plist: &Path) -> Result<()> {
            let name = plist.file_name().unwrap().to_string_lossy();
            self.calls.borrow_mut().push(format!("bootstrap {name}"));
            if self.refuse {
                bail!("launchctl could not load the agent");
            }
            Ok(())
        }

        fn bootout(&self, label: &str) -> Result<()> {
            self.calls.borrow_mut().push(format!("bootout {label}"));
            Ok(())
        }
    }

    #[derive(Default)]
    struct MemoryHolders(RefCell<HashMap<String, LeaseHolder>>);

    impl HolderStore for MemoryHolders {
        fn holder(&self, label: &str) -> Result<LeaseHolder> {
            Ok(*self
                .0
                .borrow_mut()
                .entry(label.to_string())
                .or_insert_with(LeaseHolder::generate))
        }

        fn forget(&self, label: &str) -> Result<()> {
            self.0.borrow_mut().remove(label);
            Ok(())
        }
    }

    #[test]
    fn install_writes_the_job_and_loads_it() {
        let dir = tempfile::tempdir().unwrap();
        let launchd = FakeLaunchd::default();

        let path = install(dir.path(), &launchd, &job()).unwrap();

        assert_eq!(path, dir.path().join("com.slashfs.agent.abababab.plist"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            job().plist().unwrap()
        );
        assert_eq!(
            launchd.calls.borrow().last().unwrap(),
            "bootstrap com.slashfs.agent.abababab.plist"
        );
    }

    #[test]
    fn installing_again_stops_the_running_agent_before_loading_the_new_job() {
        let dir = tempfile::tempdir().unwrap();
        let launchd = FakeLaunchd::default();
        install(dir.path(), &launchd, &job()).unwrap();
        launchd.calls.borrow_mut().clear();

        install(dir.path(), &launchd, &job()).unwrap();

        assert_eq!(
            *launchd.calls.borrow(),
            [
                "bootout com.slashfs.agent.abababab",
                "bootstrap com.slashfs.agent.abababab.plist"
            ]
        );
    }

    #[test]
    fn an_install_launchd_refuses_leaves_no_job_file() {
        let dir = tempfile::tempdir().unwrap();
        let launchd = FakeLaunchd {
            refuse: true,
            ..FakeLaunchd::default()
        };

        assert!(install(dir.path(), &launchd, &job()).is_err());

        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn uninstall_removes_every_slashfs_agent_and_leaves_other_jobs() {
        let (dir, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let state = state.path().join("agent");
        let launchd = FakeLaunchd::default();
        let holders = MemoryHolders::default();
        let other = Job {
            drive_id: [0x12; 32],
            ..job()
        };
        for job in [job(), other] {
            install(dir.path(), &launchd, &job).unwrap();
            holders.holder(&job.label()).unwrap();
            PendingRecord::in_dir(&state, &job.label()).quitting(5);
        }
        std::fs::write(dir.path().join("com.example.other.plist"), "theirs").unwrap();
        launchd.calls.borrow_mut().clear();

        let removed = uninstall(dir.path(), &state, &launchd, &holders).unwrap();

        let labels: Vec<&str> = removed.iter().map(|job| job.label.as_str()).collect();
        assert_eq!(
            labels,
            ["com.slashfs.agent.12121212", "com.slashfs.agent.abababab"]
        );
        assert_eq!(
            *launchd.calls.borrow(),
            [
                "bootout com.slashfs.agent.12121212",
                "bootout com.slashfs.agent.abababab"
            ]
        );
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["com.example.other.plist"]);
        assert!(holders.0.borrow().is_empty());
        assert!(!state.exists());
    }

    #[test]
    fn uninstall_reports_changes_the_stopped_agent_could_not_commit() {
        let (dir, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let launchd = FakeLaunchd::default();
        install(dir.path(), &launchd, &job()).unwrap();
        // What the agent leaves when launchd kills it before its Commit lands.
        PendingRecord::in_dir(state.path(), &job().label()).quitting(7);

        let removed = uninstall(
            dir.path(),
            state.path(),
            &launchd,
            &MemoryHolders::default(),
        )
        .unwrap();

        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].lost, Some(7));
    }

    /// launchd, failing to stop one job.
    struct StuckLaunchd {
        stuck: String,
        calls: RefCell<Vec<String>>,
    }

    impl Launchd for StuckLaunchd {
        fn bootstrap(&self, _plist: &Path) -> Result<()> {
            Ok(())
        }

        fn bootout(&self, label: &str) -> Result<()> {
            self.calls.borrow_mut().push(label.to_string());
            if label == self.stuck {
                bail!("launchctl could not stop the agent");
            }
            Ok(())
        }
    }

    #[test]
    fn uninstall_removes_the_other_agents_when_one_will_not_stop() {
        let (dir, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let other = Job {
            drive_id: [0x12; 32],
            ..job()
        };
        for job in [job(), other.clone()] {
            install(dir.path(), &FakeLaunchd::default(), &job).unwrap();
        }
        let launchd = StuckLaunchd {
            stuck: other.label(),
            calls: RefCell::default(),
        };

        let err = uninstall(
            dir.path(),
            state.path(),
            &launchd,
            &MemoryHolders::default(),
        )
        .unwrap_err();

        assert!(format!("{err:#}").contains("could not stop"), "{err:#}");
        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["com.slashfs.agent.12121212.plist"]);
    }

    /// Holder IDs the Keychain will not delete, as when it is locked.
    struct LockedHolders;

    impl HolderStore for LockedHolders {
        fn holder(&self, _label: &str) -> Result<LeaseHolder> {
            Ok(LeaseHolder::generate())
        }

        fn forget(&self, _label: &str) -> Result<()> {
            bail!("the Keychain is locked")
        }
    }

    #[test]
    fn an_uninstall_that_cannot_forget_the_holder_keeps_the_job_file_to_try_again() {
        let (dir, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let launchd = FakeLaunchd::default();
        let path = install(dir.path(), &launchd, &job()).unwrap();

        let err = uninstall(dir.path(), state.path(), &launchd, &LockedHolders).unwrap_err();

        assert!(format!("{err:#}").contains("locked"), "{err:#}");
        // The next uninstall finds the job by its file, and removes what is left.
        assert!(path.exists());
        let removed = uninstall(
            dir.path(),
            state.path(),
            &launchd,
            &MemoryHolders::default(),
        )
        .unwrap();
        assert_eq!(removed.len(), 1);
        assert!(!path.exists());
    }

    #[test]
    fn uninstall_with_no_agent_installed_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("LaunchAgents");
        let launchd = FakeLaunchd::default();

        let removed = uninstall(
            &missing,
            &dir.path().join("agent"),
            &launchd,
            &MemoryHolders::default(),
        )
        .unwrap();

        assert!(removed.is_empty());
        assert!(launchd.calls.borrow().is_empty());
    }

    #[test]
    fn a_quit_cut_short_is_reported_once_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("agent");
        PendingRecord::in_dir(&state, "job").quitting(3 * 1024 * 1024);

        // The next run, after launchd killed this one.
        let next = PendingRecord::in_dir(&state, "job");

        assert_eq!(next.take().unwrap(), Some(3 * 1024 * 1024));
        assert_eq!(next.take().unwrap(), None);
    }

    #[test]
    fn a_quit_that_committed_everything_leaves_nothing_to_report() {
        let dir = tempfile::tempdir().unwrap();
        let record = PendingRecord::in_dir(dir.path(), "job");
        record.quitting(10);

        record.committed();

        assert_eq!(
            PendingRecord::in_dir(dir.path(), "job").take().unwrap(),
            None
        );
    }

    #[test]
    fn the_loss_message_says_how_much_was_lost_on_which_drive() {
        assert_eq!(
            lost_last_time("Photos", 3 * 1024 * 1024),
            "When slashfs last stopped, 3.0 MiB of saved changes on Drive \"Photos\" had not \
             been Committed, so they are lost."
        );
        assert!(lost_last_time("Photos", 0).contains("changes to file names or folders"));
    }
}
