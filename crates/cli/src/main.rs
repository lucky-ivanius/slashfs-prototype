//! The `slashfs` command-line client (SPEC §4.1).
//!
//! On Linux it is the published CLI for Agents. It signs in only with the Agent token in
//! `SLASHFS_AGENT_TOKEN`, which it keeps in RAM, and mounts only the Agent's Drives
//! (ADR-0018):
//!
//! - `slashfs mount <drive> [mountpoint]` mounts a Drive with FUSE and serves it until it is
//!   unmounted, read-only if the Agent is. Saved files are Committed a few seconds after the
//!   last change. Macs and other sandboxes may write to the Drive at the same time
//!   (SPEC §5.6).
//! - `slashfs unmount [mountpoint]` unmounts it, and waits until nothing is Pending.
//! - `slashfs status` shows each mounted Drive's Pending bytes and its last Commit.
//!
//! On macOS it is an internal development tool, not published. It mounts over loopback NFS,
//! keeps its secrets in the legacy Keychain (see [`keychain`]), never mounts at login (the
//! macOS app does, ADR-0013), and has these commands besides (see [`mac`]):
//!
//! - `slashfs login` signs in with Clerk in the browser and keeps the session in the macOS
//!   Keychain. Every other command except `unmount` and `status` needs it (SPEC §4.2), or,
//!   for `mount`, an Agent token in `SLASHFS_AGENT_TOKEN`.
//! - `slashfs init [name]` sets slashfs up on this Mac and makes a Drive. The first time,
//!   it creates the Master Key and keeps it in the Keychain, showing nothing. The Drive's
//!   Key, wrapped under the Workspace Key, goes to the Drive's Durable Object on the
//!   Coordinator.
//! - `slashfs recover` puts the Master Key on a Mac from the Recovery Key, as the 24 words
//!   or the code, and `slashfs recovery-key` shows it in both forms.
//! - `slashfs seed <drive> <dir>` commits a local folder as the whole content of a Drive,
//!   reads every file back to prove the round-trip, and moves the Drive's Head. If another
//!   writer Committed meanwhile, the seed is merged with theirs path by path (SPEC §5.6).
//! - `slashfs cat <drive> <path>` reads a file back from a Drive and writes it to stdout.
//!
//! Drives are named: the Head comes from the Coordinator and the keys from the Keychain or
//! the Agent token (ADR-0009). Drive *content* never touches local disk (SPEC §1): a seeded
//! folder is only ever read, `cat` output goes to stdout, and a mount keeps what is saved in
//! RAM.
//!
//! Sign-in, the Drives and their mounts are `slashfs-client`'s; this binary parses
//! commands and talks to the terminal.
//!
//! Every command defaults to 0G Galileo, except in a build with the `mainnet` feature, as
//! the published Linux CLI is, which defaults to 0G mainnet. See [`slashfs_client::network`]
//! for the networks and the services each one uses.

#[cfg(target_os = "macos")]
mod drives;
#[cfg(target_os = "macos")]
mod keychain;
#[cfg(target_os = "macos")]
mod mac;
mod mount_cmd;
mod network_arg;
#[cfg(target_os = "macos")]
mod source_walk;
mod status;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use network_arg::NetworkArg;

/// slashfs: a zero-disk virtual drive backed by 0G Storage.
#[derive(Parser)]
#[command(name = "slashfs", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in with your invited account, so the Coordinator pays for your Commits.
    ///
    /// Opens the sign-in page in your browser and waits for you to finish. The session is
    /// kept in the macOS Keychain.
    #[cfg(target_os = "macos")]
    Login {
        /// The network to sign in for. Each 0G network has its own Coordinator.
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Set slashfs up on this Mac, and make a Drive.
    ///
    /// The first time, this creates your Master Key and keeps it in the macOS Keychain.
    /// Later runs make more Drives with the same Master Key. `slashfs recovery-key` shows it
    /// as your Recovery Key.
    #[cfg(target_os = "macos")]
    Init {
        /// The new Drive's name. It is only ever stored encrypted.
        #[arg(default_value = drives::DEFAULT_DRIVE_NAME)]
        name: String,

        /// The network to make the Drive on.
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Put your Master Key on this Mac from your Recovery Key.
    ///
    /// Use it on a new Mac, or if this Mac's Keychain lost the Master Key. Enter the 24
    /// words or the code. It is read from the terminal without being shown, or from stdin
    /// if that is not a terminal.
    #[cfg(target_os = "macos")]
    Recover {
        /// The network your Drives are on.
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Show your Recovery Key: your Master Key as 24 words and as a code.
    ///
    /// Either one, with your sign-in, opens your Drives on a Mac that doesn't have your
    /// Master Key. Keep a copy somewhere safe.
    #[cfg(target_os = "macos")]
    RecoveryKey {
        /// The network your Drives are on.
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Commit a local folder as the whole content of a Drive, and verify the round-trip.
    #[cfg(target_os = "macos")]
    Seed {
        /// The Drive's name.
        drive: String,

        /// The folder to seed. It is only read, never written.
        dir: PathBuf,

        /// The network the Drive is on. The Coordinator pays.
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Read a file back from a Drive and write it to stdout.
    #[cfg(target_os = "macos")]
    Cat {
        /// The Drive's name.
        drive: String,

        /// Slash-separated path of the file within the Drive.
        path: String,

        /// The Workspace the Drive is in: its ID, or a shared Workspace's name. Without it, a
        /// name two of your Drives have is the one in your personal Workspace.
        #[arg(long)]
        workspace: Option<String>,

        /// The network the Drive is on.
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Mount a Drive and serve it until it is unmounted.
    ///
    /// Runs in the foreground. A save returns as soon as it is encrypted in RAM, and is
    /// Committed to 0G a few seconds after the last change. Unmount with `slashfs unmount`
    /// from another terminal, or with Ctrl-C here; this then Commits whatever is still
    /// Pending before it quits.
    ///
    /// Macs and sandboxes may write to one Drive at once. Changes to different files all
    /// land; when two of them change the same file, the later Commit wins. Changes made
    /// elsewhere show here within seconds.
    ///
    /// With SLASHFS_AGENT_TOKEN set, it signs in as that Agent and mounts one of the Agent's
    /// Drives, read-only if the Agent is. On Linux that is the only way to sign in; on macOS,
    /// without it, `mount` uses `slashfs login`.
    Mount {
        /// The Drive's name.
        drive: String,

        /// An empty folder to mount the Drive on. Created if missing. Defaults to
        /// `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive ID>`.
        mountpoint: Option<PathBuf>,

        /// The Workspace the Drive is in: its ID, or a shared Workspace's name. Without it, a
        /// name two of your Drives have is the one in your personal Workspace.
        #[arg(long)]
        workspace: Option<String>,

        /// The network the Drive is on.
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Unmount a mounted Drive, or every mounted Drive if no mountpoint is given.
    ///
    /// Waits until everything saved on the Drive is Committed.
    Unmount {
        /// Where the Drive is mounted.
        mountpoint: Option<PathBuf>,

        /// Unmount even if files are open on the Drive; reads of them then fail.
        #[arg(long)]
        force: bool,
    },

    /// Show how much each mounted Drive has Pending, and when it last Committed.
    Status,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => ExitCode::SUCCESS, // `slashfs --version` / `--help` handled by clap.
        #[cfg(target_os = "macos")]
        Some(Command::Login { network }) => run(|| mac::cmd_login(network.into())),
        #[cfg(target_os = "macos")]
        Some(Command::Init { name, network }) => run(|| mac::cmd_init(&name, network.into())),
        #[cfg(target_os = "macos")]
        Some(Command::Recover { network }) => run(|| mac::cmd_recover(network.into())),
        #[cfg(target_os = "macos")]
        Some(Command::RecoveryKey { network }) => run(|| mac::cmd_recovery_key(network.into())),
        #[cfg(target_os = "macos")]
        Some(Command::Seed {
            drive,
            dir,
            network,
        }) => run(|| mac::cmd_seed(&drive, &dir, network.into())),
        #[cfg(target_os = "macos")]
        Some(Command::Cat {
            drive,
            path,
            workspace,
            network,
        }) => run(|| mac::cmd_cat(&drive, workspace.as_deref(), &path, network.into())),
        Some(Command::Mount {
            drive,
            mountpoint,
            workspace,
            network,
        }) => run(|| {
            init_logging();
            mount_cmd::mount(&drive, workspace.as_deref(), mountpoint, network.into())
        }),
        Some(Command::Unmount { mountpoint, force }) => {
            run(|| mount_cmd::unmount(mountpoint, force))
        }
        Some(Command::Status) => run(mount_cmd::status),
    }
}

/// Sends the warnings of the mount and its NFS or FUSE server to stderr.
fn init_logging() {
    tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::WARN)
        .with_writer(std::io::stderr)
        .init();
}

/// Runs a command, turning any error into a non-zero exit with a message on stderr.
fn run(f: impl FnOnce() -> anyhow::Result<()>) -> ExitCode {
    match f() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // Print the whole error chain so the cause is visible (obs-error-chain).
            eprintln!("slashfs: {err:#}");
            ExitCode::FAILURE
        }
    }
}
