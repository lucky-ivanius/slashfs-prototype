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

/// slashfs: a zero-disk virtual drive backed by 0G Storage
#[derive(Parser)]
#[command(name = "slashfs", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in with your invited account, so the Coordinator pays for your Commits
    ///
    /// Opens the sign-in page in your browser. The session is kept in the macOS Keychain
    #[cfg(target_os = "macos")]
    Login {
        /// The network to sign in for. Each 0G network has its own Coordinator
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Set slashfs up on this Mac, and make a Drive
    ///
    /// The first run creates your Master Key and keeps it in the macOS Keychain
    #[cfg(target_os = "macos")]
    Init {
        /// The new Drive's name. It is only ever stored encrypted
        #[arg(default_value = drives::DEFAULT_DRIVE_NAME)]
        name: String,

        /// The network to make the Drive on
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Put your Master Key on this Mac from your Recovery Key
    ///
    /// Enter the 24 words or the code. They are read without echo, or from stdin
    #[cfg(target_os = "macos")]
    Recover {
        /// The network your Drives are on
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Show your Recovery Key, as 24 words and as a code
    ///
    /// With your sign-in, it opens your Drives on any Mac. Keep a copy somewhere safe
    #[cfg(target_os = "macos")]
    RecoveryKey {
        /// The network your Drives are on
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Commit a local folder as the whole content of a Drive, and verify the round-trip
    #[cfg(target_os = "macos")]
    Seed {
        /// The Drive's name
        drive: String,

        /// The folder to seed. It is only read, never written
        dir: PathBuf,

        /// The network the Drive is on
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Read a file back from a Drive and write it to stdout
    #[cfg(target_os = "macos")]
    Cat {
        /// The Drive's name
        drive: String,

        /// Slash-separated path of the file within the Drive
        path: String,

        /// The Workspace's ID or shared name. Without it, your personal Workspace wins a tie
        #[arg(long)]
        workspace: Option<String>,

        /// The network the Drive is on
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Mount a Drive and serve it in the foreground until it is unmounted
    ///
    /// Saves are Committed to 0G a few seconds after the last change. With
    /// SLASHFS_AGENT_TOKEN set, it signs in as that Agent, the only sign-in on Linux
    Mount {
        /// The Drive's name
        drive: String,

        /// An empty folder to mount on, created if missing. Defaults to a folder under
        /// ~/slashfs
        mountpoint: Option<PathBuf>,

        /// The Workspace's ID or shared name. Without it, your personal Workspace wins a tie
        #[arg(long)]
        workspace: Option<String>,

        /// The network the Drive is on
        #[arg(long, value_enum, default_value_t = NetworkArg::DEFAULT)]
        network: NetworkArg,
    },

    /// Unmount a Drive, or every mounted Drive, after everything saved is Committed
    Unmount {
        /// Where the Drive is mounted
        mountpoint: Option<PathBuf>,

        /// Unmount even if files are open on the Drive. Reads of them then fail
        #[arg(long)]
        force: bool,
    },

    /// Show each mounted Drive's Pending bytes and its last Commit
    Status,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => ExitCode::SUCCESS,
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

fn init_logging() {
    tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::WARN)
        .with_writer(std::io::stderr)
        .init();
}

fn run(f: impl FnOnce() -> anyhow::Result<()>) -> ExitCode {
    match f() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("slashfs: {err:#}");
            ExitCode::FAILURE
        }
    }
}
