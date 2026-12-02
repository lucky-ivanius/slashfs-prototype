mod account;
mod drives;
mod mount_cmd;
mod network;
mod signed_in;
mod status;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;

/// slashfs: a zero-disk virtual drive backed by 0G Storage
///
/// The Network comes from SLASHFS_NETWORK, `mainnet` or `testnet`. Unset, it is the build's
/// default. With SLASHFS_AGENT_TOKEN set, commands sign in as that Agent
#[derive(Parser)]
#[command(name = "slashfs", version, propagate_version = true)]
struct Cli {
    /// Print errors only
    #[arg(short, long, global = true)]
    quiet: bool,

    /// Answer yes to every question
    #[arg(short, long, global = true)]
    yes: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in with your invited account, so the Coordinator pays for your Commits
    ///
    /// Opens the sign-in page in your browser. The session is kept in this OS's secret store
    Login {
        /// Print the sign-in URL instead of opening the browser, such as over SSH
        #[arg(long)]
        no_browser: bool,
    },

    /// Forget your sign-in on this device
    Logout,

    /// Show who is signed in, on which Network, and whether this device has your Master Key
    Whoami,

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
    },

    /// Unmount a Drive, or every mounted Drive, after everything saved is Committed
    Unmount {
        /// Where the Drive is mounted
        mountpoint: Option<PathBuf>,

        /// Unmount even if files are open on the Drive. Reads of them then fail
        #[arg(long)]
        force: bool,
    },

    /// Show each mounted Drive's Network, Pending bytes and last Commit
    Status,

    /// Show or restore your Recovery Key
    #[command(subcommand)]
    RecoveryKey(RecoveryKeyCommand),

    /// Set slashfs up on this device, and make a Drive
    ///
    /// The first run creates your Master Key and keeps it in this OS's secret store
    Init {
        /// The new Drive's name. It is only ever stored encrypted
        #[arg(default_value = drives::DEFAULT_DRIVE_NAME)]
        name: String,
    },

    /// Commit a local folder as the whole content of a Drive, and verify the round-trip
    Seed {
        /// The Drive's name
        drive: String,

        /// The folder to seed. It is only read, never written
        dir: PathBuf,
    },

    /// Read a file back from a Drive and write it to stdout
    Cat {
        /// The Drive's name
        drive: String,

        /// Slash-separated path of the file within the Drive
        path: String,

        /// The Workspace's ID or shared name. Without it, your personal Workspace wins a tie
        #[arg(long)]
        workspace: Option<String>,
    },

    /// Print a shell completion script
    Completions {
        /// The shell to complete for
        shell: CompletionShell,
    },

    /// Print slashfs's version
    Version,
}

#[derive(Clone, Copy, ValueEnum)]
enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl From<CompletionShell> for Shell {
    fn from(shell: CompletionShell) -> Self {
        match shell {
            CompletionShell::Bash => Self::Bash,
            CompletionShell::Zsh => Self::Zsh,
            CompletionShell::Fish => Self::Fish,
        }
    }
}

#[derive(Subcommand)]
enum RecoveryKeyCommand {
    /// Print your Recovery Key, as 24 words and as a code
    ///
    /// With your sign-in, it opens your Drives on any device. Keep a copy somewhere safe
    Show,

    /// Put your Master Key on this device from your Recovery Key
    ///
    /// Enter the 24 words or the code. They are read without echo, or from stdin
    Restore,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    ui::set_flags(cli.quiet, cli.yes);
    let Some(command) = cli.command else {
        // A bare `slashfs` shows what it can do
        let _ = Cli::command().print_help();
        return ExitCode::SUCCESS;
    };
    run(|| match command {
        Command::Login { no_browser } => account::login(network::from_env()?, no_browser),
        Command::Logout => account::logout(network::from_env()?),
        Command::Whoami => account::whoami(network::from_env()?),
        Command::Mount {
            drive,
            mountpoint,
            workspace,
        } => {
            let network = network::from_env()?;
            init_logging();
            mount_cmd::mount(&drive, workspace.as_deref(), mountpoint, network)
        }
        Command::Unmount { mountpoint, force } => mount_cmd::unmount(mountpoint, force),
        Command::Status => mount_cmd::status(),
        Command::RecoveryKey(RecoveryKeyCommand::Show) => {
            account::show_recovery_key(network::from_env()?)
        }
        Command::RecoveryKey(RecoveryKeyCommand::Restore) => {
            account::restore_recovery_key(network::from_env()?)
        }
        Command::Init { name } => account::init(&name, network::from_env()?),
        Command::Seed { drive, dir } => account::seed(&drive, &dir, network::from_env()?),
        Command::Cat {
            drive,
            path,
            workspace,
        } => account::cat(&drive, workspace.as_deref(), &path, network::from_env()?),
        Command::Completions { shell } => {
            let shell = Shell::from(shell);
            clap_complete::generate(
                shell,
                &mut Cli::command(),
                "slashfs",
                &mut std::io::stdout(),
            );
            Ok(())
        }
        Command::Version => {
            println!("slashfs {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
    })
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
