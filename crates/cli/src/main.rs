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

    /// Answer yes to questions that confirm an action
    #[arg(short, long, global = true)]
    yes: bool,

    /// The Workspace's ID or Slug. Drive Slugs are looked up in it. Defaults to your personal
    /// Workspace, `personal`
    #[arg(short, long, global = true, env = "SLASHFS_WORKSPACE")]
    workspace: Option<String>,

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
    /// SLASHFS_AGENT_TOKEN set, it signs in as that Agent
    Mount {
        /// The Drive's ID, a unique prefix of at least 8 characters of it, or its Slug
        drive: String,

        /// An empty folder to mount on, created if missing. Defaults to a folder under
        /// ~/slashfs
        mountpoint: Option<PathBuf>,
    },

    /// Unmount a Drive, or every mounted Drive, after everything saved is Committed
    Unmount {
        /// Where the Drive is mounted
        mountpoint: Option<PathBuf>,

        /// Unmount even if files are open on the Drive. Reads of them then fail
        #[arg(long)]
        force: bool,
    },

    /// Show each mounted Drive's ID, Slug, Network, Pending bytes and last Commit
    Status,

    /// Show or restore your Recovery Key
    #[command(subcommand)]
    RecoveryKey(RecoveryKeyCommand),

    /// List, show, make and seed Drives
    #[command(subcommand)]
    Drives(DrivesCommand),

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
enum DrivesCommand {
    /// List the Workspace's Drives, with their IDs, Slugs and names
    List,

    /// Show a Drive's ID, Slug, name, Workspace, Head, last Commit and where it is mounted
    Get {
        /// The Drive's ID, a unique prefix of at least 8 characters of it, or its Slug
        drive: String,
    },

    /// Make a Drive in the Workspace, and print its ID and Slug
    ///
    /// On your first device, it also creates your Master Key and keeps it in this OS's secret
    /// store
    Create {
        /// The new Drive's name. It is only ever stored encrypted
        name: String,
    },

    /// Commit a local folder as the whole content of a Drive, and verify the round-trip
    ///
    /// Asks before replacing a Drive that has content, unless -y is given
    Seed {
        /// The Drive's ID, a unique prefix of at least 8 characters of it, or its Slug
        drive: String,

        /// The folder to seed. It is only read, never written
        dir: PathBuf,

        /// List the files a seed would Commit, and Commit nothing
        #[arg(long)]
        dry_run: bool,
    },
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
    let workspace = cli.workspace.as_deref();
    let Some(command) = cli.command else {
        // A bare `slashfs` shows what it can do
        let _ = Cli::command().print_help();
        return ExitCode::SUCCESS;
    };
    run(|| match command {
        Command::Login { no_browser } => account::login(network::from_env()?, no_browser),
        Command::Logout => account::logout(network::from_env()?),
        Command::Whoami => account::whoami(network::from_env()?),
        Command::Mount { drive, mountpoint } => {
            let network = network::from_env()?;
            init_logging();
            mount_cmd::mount(&drive, workspace, mountpoint, network)
        }
        Command::Unmount { mountpoint, force } => mount_cmd::unmount(mountpoint, force),
        Command::Status => mount_cmd::status(),
        Command::RecoveryKey(RecoveryKeyCommand::Show) => {
            account::show_recovery_key(network::from_env()?)
        }
        Command::RecoveryKey(RecoveryKeyCommand::Restore) => {
            account::restore_recovery_key(network::from_env()?)
        }
        Command::Drives(command) => {
            let network = network::from_env()?;
            match command {
                DrivesCommand::List => drives::list(network, workspace),
                DrivesCommand::Get { drive } => drives::get(network, workspace, &drive),
                DrivesCommand::Create { name } => drives::create(network, workspace, &name),
                DrivesCommand::Seed {
                    drive,
                    dir,
                    dry_run,
                } => drives::seed(network, workspace, &drive, &dir, dry_run),
            }
        }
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
