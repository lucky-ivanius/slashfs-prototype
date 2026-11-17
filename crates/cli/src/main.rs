//! The `slashfs` command-line client (SPEC §4.1).
//!
//! - `slashfs login` signs in with Clerk in the browser and keeps the session in the macOS
//!   Keychain. Every other command except `unmount` needs it (SPEC §4.2).
//! - `slashfs init [name]` sets slashfs up on this Mac and makes a Drive. The first time,
//!   it creates the Master Key, keeps it in the Keychain, and shows it once as a 24-word
//!   Recovery Phrase. The Drive's Key, wrapped under the Master Key, goes to the Drive's
//!   Durable Object on the Relayer.
//! - `slashfs recover` puts the Master Key back on a Mac from the Recovery Phrase.
//! - `slashfs seed <drive> <dir>` commits a local folder as the whole content of a Drive,
//!   reads every file back to prove the round-trip, and moves the Drive's Head.
//! - `slashfs cat <drive> <path>` reads a file back from a Drive and writes it to stdout.
//! - `slashfs mount <drive> [mountpoint]` mounts a Drive over loopback NFS and serves it
//!   until it is unmounted. Saved files are Committed a few seconds after the last change.
//!   One Mac at a time holds a Drive's Writer Lease and writes to it; on any other it
//!   mounts read-only. `--take-over` moves the lease to this Mac (SPEC §5.6).
//!   `slashfs unmount [mountpoint]` unmounts it, and waits until nothing is Pending.
//! - `slashfs drive list` lists the user's Drives, whether each is mounted here, and whether it
//!   mounts at login.
//! - `slashfs status` shows each mounted Drive's Pending bytes and its last Commit.
//!   `--watch` keeps it running, and shows the status again each time it changes.
//! - `slashfs session` says whether this Mac is signed in on the network.
//! - `slashfs agent install <drive>` installs a launchd agent that mounts the Drive at
//!   every login and keeps it mounted; `slashfs agent uninstall` removes it (see [`agent`]).
//!
//! With `--json`, a command writes only JSON events to stdout, for the Apps (see
//! [`json`]). So far `login`, `session`, `drive list` and `status` have JSON output; any other
//! command ends with a `json_unsupported` error. `login --json` doesn't open the browser: it sends
//! the sign-in URL as an `open_url` event for the App to open.
//!
//! Drives are named: the Head comes from the Relayer and the keys from the Keychain
//! (ADR-0009). Drive *content* never touches local disk (SPEC §1): a seeded folder is only
//! ever read, `cat` output goes to stdout, and a mount keeps what is saved in RAM.
//!
//! Every command defaults to 0G Galileo; `--network` picks another. See [`storage_backend`] for the networks and the
//! services each one uses.

mod agent;
mod drive_cmd;
mod drives;
mod json;
mod keys;
mod memory_pressure;
mod mount_cmd;
mod notify;
mod sign_in;
mod source_walk;
mod status;
mod storage_backend;
mod watch;

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, anyhow, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use slashfs_core::lease::{LeaseConfig, LeaseHolder, LeaseStatus};
use slashfs_core::relayer::RelayerError;
use slashfs_core::{Head, SourceDir, Storage};

use drives::DriveDirectory;
use json::{CodedError, ErrorCode, Events};
use keys::MasterKeyStore;
use storage_backend::{Access, Network, Services};

/// slashfs: a zero-disk virtual drive backed by 0G Storage.
#[derive(Parser)]
#[command(name = "slashfs", version)]
struct Cli {
    /// Write only newline-delimited JSON events to stdout, for the Apps and for scripts.
    /// Each command ends with one `result` or `error` event.
    #[arg(long, global = true)]
    json: bool,

    /// The 0G network to work on. Each network has its own Relayer and its own Drives.
    /// `status` and `unmount` cover the Drives of every network.
    #[arg(long, global = true, value_enum, default_value_t = Network::Galileo)]
    network: Network,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in with your invited account, so the Relayer pays for your Commits.
    ///
    /// Opens the sign-in page in your browser and waits up to 5 minutes for you to finish.
    /// The session is kept in the macOS Keychain. With `--json`, the sign-in page's URL is
    /// sent as an `open_url` event instead, for the caller to open.
    Login,

    /// Set slashfs up on this Mac, and make a Drive.
    ///
    /// The first time, this creates your Master Key, keeps it in the macOS Keychain, and
    /// shows it once as a 24-word Recovery Phrase. Later runs make more Drives with the
    /// same Master Key.
    Init {
        /// The new Drive's name. It is only ever stored encrypted.
        #[arg(default_value = drives::DEFAULT_DRIVE_NAME)]
        name: String,
    },

    /// Put your Master Key on this Mac from your Recovery Phrase.
    ///
    /// Use it on a new Mac, or if this Mac's Keychain lost the Master Key. The phrase is
    /// read from the terminal without being shown, or from stdin if that is not a terminal.
    Recover,

    /// Commit a local folder as the whole content of a Drive, and verify the round-trip.
    Seed {
        /// The Drive's name.
        drive: String,

        /// The folder to seed. It is only read, never written.
        dir: PathBuf,
    },

    /// Read a file back from a Drive and write it to stdout.
    Cat {
        /// The Drive's name.
        drive: String,

        /// Slash-separated path of the file within the Drive.
        path: String,
    },

    /// Mount a Drive and serve it until it is unmounted.
    ///
    /// Runs in the foreground. A save returns as soon as it is encrypted in RAM, and is
    /// Committed to 0G a few seconds after the last change. Unmount with `slashfs unmount`
    /// from another terminal, by ejecting the Drive in Finder, or with Ctrl-C here; this
    /// then Commits whatever is still Pending before it quits.
    ///
    /// One Mac at a time writes to a Drive. If it is mounted for writing on another Mac,
    /// it mounts read-only here, as it is at that moment.
    Mount {
        /// The Drive's name.
        drive: String,

        /// An empty folder to mount the Drive on. Created if missing. Defaults to
        /// `~/slashfs/<Drive name>`.
        mountpoint: Option<PathBuf>,

        /// Take the Drive over from the Mac writing to it, and mount it for writing here.
        /// That Mac Commits what it has Pending and turns read-only first; this waits for
        /// it, or up to 2 minutes if that Mac has stopped.
        #[arg(long)]
        take_over: bool,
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

    /// Your Drives on the network.
    Drive {
        #[command(subcommand)]
        command: DriveCommand,
    },

    /// Show how much each mounted Drive has Pending, and when it last Committed.
    Status {
        /// Keep running, and show the status again each time it changes. With `--json`,
        /// each report is a `status` event, and there is no `result`.
        #[arg(long)]
        watch: bool,
    },

    /// Show whether this Mac is signed in on the network.
    ///
    /// Looks only at the session in the macOS Keychain, without asking Clerk. Fails if
    /// there is no session, or it has expired and can't be refreshed.
    Session,

    /// Mount a Drive whenever you log in, with no terminal open.
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
}

#[derive(Subcommand)]
enum DriveCommand {
    /// List your Drives on the network, whether each is mounted here, and whether it
    /// mounts at login.
    List,
}

#[derive(Subcommand)]
enum AgentCommand {
    /// Mount a Drive at `~/slashfs/<Drive name>` now and at every login, and keep it
    /// mounted.
    ///
    /// A launchd agent mounts it with the Master Key from the Keychain, and starts it again
    /// if it stops. Unmounting the Drive, with `slashfs unmount` or Eject in Finder, leaves
    /// it unmounted until the next login. At logout or shutdown it Commits what is Pending
    /// first, and tells you at the next login if it could not.
    Install {
        /// The Drive's name.
        drive: String,
    },

    /// Remove the agent: unmount its Drives once what they have Pending is Committed, and
    /// stop mounting them at login.
    Uninstall,

    /// What launchd runs: mount the Drive with this ID and serve it.
    #[command(hide = true)]
    Run {
        /// The Drive's ID, in hex.
        drive_id: String,
    },
}

/// The exit status of a command line that does not parse, as clap gives it.
const USAGE_EXIT: u8 = 2;

fn main() -> ExitCode {
    let matches = match Cli::command().try_get_matches() {
        Ok(matches) => matches,
        Err(e) => return parse_failed(&e),
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => return parse_failed(&e.format(&mut Cli::command())),
    };
    let network = cli.network;
    match cli.command {
        None if cli.json => {
            Events::stdout().error(ErrorCode::Usage, "no command was given");
            ExitCode::from(USAGE_EXIT)
        }
        None => ExitCode::SUCCESS, // `slashfs --version` / `--help` handled by clap.
        Some(command) if cli.json => run_json(&command, &command_name(&matches), network),
        Some(Command::Login) => run(|| cmd_login(network)),
        Some(Command::Init { name }) => run(|| cmd_init(&name, network)),
        Some(Command::Recover) => run(|| cmd_recover(network)),
        Some(Command::Seed { drive, dir }) => run(|| cmd_seed(&drive, &dir, network)),
        Some(Command::Cat { drive, path }) => run(|| cmd_cat(&drive, &path, network)),
        Some(Command::Mount {
            drive,
            mountpoint,
            take_over,
        }) => run(|| {
            init_logging();
            mount_cmd::mount(&drive, mountpoint, network, take_over)
        }),
        Some(Command::Unmount { mountpoint, force }) => {
            run(|| mount_cmd::unmount(mountpoint, force))
        }
        Some(Command::Drive {
            command: DriveCommand::List,
        }) => run(|| drive_cmd::cmd_list(network)),
        Some(Command::Status { watch: false }) => run(mount_cmd::status),
        Some(Command::Status { watch: true }) => run(watch::status_watch),
        Some(Command::Session) => run(|| cmd_session(network)),
        Some(Command::Agent { command }) => match command {
            AgentCommand::Install { drive } => run(|| agent::cmd_install(&drive, network)),
            AgentCommand::Uninstall => run(agent::cmd_uninstall),
            AgentCommand::Run { drive_id } => run(|| {
                init_logging();
                agent::cmd_run(&drive_id, network)
            }),
        },
    }
}

/// Reports a command line that does not parse: as clap does, or as an `error` event under
/// `--json`. `--help` and `--version` print as usual either way.
fn parse_failed(e: &clap::Error) -> ExitCode {
    if !e.use_stderr() || !json_requested(std::env::args_os().skip(1)) {
        e.exit();
    }
    Events::stdout().error(ErrorCode::Usage, &usage_message(&e.to_string()));
    ExitCode::from(USAGE_EXIT)
}

/// Whether `args` ask for `--json`, for a command line clap could not parse.
fn json_requested(args: impl IntoIterator<Item = std::ffi::OsString>) -> bool {
    args.into_iter()
        .take_while(|arg| arg != "--")
        .any(|arg| arg == "--json")
}

/// What is wrong with a command line, from clap's message, on one line and without the
/// usage that follows it.
fn usage_message(clap_message: &str) -> String {
    let problem = clap_message.split("\n\n").next().unwrap_or_default();
    let problem = problem.strip_prefix("error: ").unwrap_or(problem);
    problem.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The command `matches` holds, as it is typed, such as `agent install`.
fn command_name(matches: &clap::ArgMatches) -> String {
    let mut names = Vec::new();
    let mut level = matches;
    while let Some((name, next)) = level.subcommand() {
        names.push(name);
        level = next;
    }
    names.join(" ")
}

/// Runs `command`, typed as `name`, under `--json`: its events on stdout, ending in one
/// `result` or `error`.
fn run_json(command: &Command, name: &str, network: Network) -> ExitCode {
    let mut events = Events::stdout();
    let done = match command {
        Command::Login => Services::for_network(network).and_then(|services| {
            sign_in::login_json(
                &services.clerk,
                &sign_in::Keychain,
                sign_in::CALLBACK_TIMEOUT,
                &mut events,
            )
        }),
        Command::Drive {
            command: DriveCommand::List,
        } => drive_cmd::list_json(network, &mut events),
        Command::Status { watch: false } => mount_cmd::status_json(&mut events),
        Command::Status { watch: true } => watch::status_watch_json(&mut events),
        Command::Session => Services::for_network(network).and_then(|services| {
            sign_in::session_json(&services.clerk, &sign_in::Keychain, &mut events)
        }),
        _ => Err(CodedError::new(
            ErrorCode::JsonUnsupported,
            format!("`slashfs {name}` has no --json output yet"),
        )
        .into()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            events.failed(&err);
            ExitCode::FAILURE
        }
    }
}

/// Sends the NFS server's warnings to stderr.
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

fn cmd_login(network: Network) -> anyhow::Result<()> {
    let services = Services::for_network(network)?;
    sign_in::login(
        &services.clerk,
        &sign_in::Keychain,
        sign_in::CALLBACK_TIMEOUT,
        |url| {
            eprintln!(
                "slashfs: opening your browser to sign in. If it does not open, visit:\n\n  {url}\n"
            );
            sign_in::open_in_browser(url)
        },
    )?;
    eprintln!("slashfs: signed in for {}.", network.label());
    Ok(())
}

fn cmd_session(network: Network) -> anyhow::Result<()> {
    let services = Services::for_network(network)?;
    if !sign_in::is_signed_in(&services.clerk, &sign_in::Keychain)? {
        bail!("not signed in for {}; run `slashfs login`", network.label());
    }
    eprintln!("slashfs: signed in for {}.", network.label());
    Ok(())
}

fn cmd_init(name: &str, network: Network) -> anyhow::Result<()> {
    drives::check_name(name)?;
    let (directory, keys) = drives::signed_in(network)?;
    let made = drives::init(&directory, &keys, name)?;
    if let Some(phrase) = &made.recovery_phrase {
        show_recovery_phrase(phrase);
    }
    let name = &made.drive.name;
    eprintln!(
        "slashfs: made Drive {name:?} on {}. Mount it with `slashfs mount {}`.",
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

/// Shows the Recovery Phrase, numbered, on stdout, and what it is for on stderr.
fn show_recovery_phrase(phrase: &str) {
    eprintln!(
        "slashfs: this is your Recovery Phrase. Write it down and keep it somewhere safe. It is \
         the only way to open your Drives on another Mac, or on this one if its Keychain loses \
         your Master Key. slashfs will not show it again.\n"
    );
    let words: Vec<&str> = phrase.split(' ').collect();
    let mut out = std::io::stdout().lock();
    for row in words.chunks(4).enumerate() {
        let (r, chunk) = row;
        let line: Vec<String> = chunk
            .iter()
            .enumerate()
            .map(|(i, word)| format!("{:>2}. {word:<10}", r * 4 + i + 1))
            .collect();
        // A closed stdout only loses the copy the user was about to see; nothing to undo.
        let _ = writeln!(out, "  {}", line.join(" ").trim_end());
    }
    let _ = writeln!(out);
}

fn cmd_recover(network: Network) -> anyhow::Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let phrase = read_recovery_phrase()?;
    let names = drives::recover(&directory, &keys, &phrase)?;
    let names: Vec<String> = names.iter().map(|n| format!("{n:?}")).collect();
    eprintln!(
        "slashfs: your Master Key is on this Mac now. It opens {}.",
        names.join(", ")
    );
    Ok(())
}

/// Reads the Recovery Phrase without echoing it, or from stdin if it is not a terminal.
fn read_recovery_phrase() -> anyhow::Result<String> {
    if std::io::stdin().is_terminal() {
        return rpassword::prompt_password("Recovery Phrase (24 words, not shown as you type): ")
            .context("reading the Recovery Phrase");
    }
    let mut phrase = String::new();
    std::io::stdin()
        .read_to_string(&mut phrase)
        .context("reading the Recovery Phrase from stdin")?;
    Ok(phrase)
}

fn cmd_seed(name: &str, dir: &Path, network: Network) -> anyhow::Result<()> {
    drives::check_name(name)?;
    let source = source_walk::read_dir(dir)?;
    let (directory, keys) = drives::signed_in(network)?;
    let store = storage_backend::connect(network, Access::Write)?;

    seed_into(&store, &directory, &keys, name, &source)?;

    eprintln!(
        "slashfs: seeded and verified {} file(s) in Drive {name:?} on {}. Mount it with \
         `slashfs mount {}`.",
        source_walk::file_count(&source),
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

/// What `seed` does once it is connected: claims the Drive's Writer Lease, commits
/// `source` as the whole content of the Drive called `name`, reads every file back to
/// check the round-trip, then moves the Drive's Head from the Head it started from, and
/// lets go of the lease. Returns the new Head.
fn seed_into<S: Storage>(
    store: &S,
    directory: &(dyn DriveDirectory + Sync),
    keys: &dyn MasterKeyStore,
    name: &str,
    source: &SourceDir,
) -> anyhow::Result<Head> {
    seed_renewing_every(
        store,
        directory,
        keys,
        name,
        source,
        &LeaseConfig::default(),
    )
}

/// [`seed_into`], renewing the Writer Lease every `lease.renew_every` while it runs.
fn seed_renewing_every<S: Storage>(
    store: &S,
    directory: &(dyn DriveDirectory + Sync),
    keys: &dyn MasterKeyStore,
    name: &str,
    source: &SourceDir,
    lease: &LeaseConfig,
) -> anyhow::Result<Head> {
    let target = drives::open(directory, keys, name)?;
    let holder = LeaseHolder::generate();
    let drive_id = &target.drive.id;
    let claim = directory
        .claim_lease(drive_id, &holder, false)
        .with_context(|| format!("claiming the Writer Lease of Drive {name:?}"))?;
    if !matches!(claim.status, LeaseStatus::Held { .. }) {
        bail!(
            "Drive {name:?} is mounted for writing somewhere else, so it can't be seeded now; \
             unmount it there first"
        );
    }
    let (done, stopped) = std::sync::mpsc::channel::<()>();
    let seeded = std::thread::scope(|scope| {
        // Renews until the seed is done. A take-over waits for the seed to let go, and a
        // lease lost anyway shows when the seed moves the Head.
        scope.spawn(move || {
            while stopped.recv_timeout(lease.renew_every)
                == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                // A failed renewal is tried again at the next one.
                let _ = directory.claim_lease(drive_id, &holder, false);
            }
        });
        let seeded = seed_holding_lease(store, directory, &target, &holder, claim.head, source);
        drop(done);
        seeded
    });
    if let Err(e) = directory.release_lease(drive_id, &holder) {
        drives::warn_lease_kept(name, &e);
    }
    seeded
}

/// The rest of [`seed_into`], once `holder` holds the Writer Lease and the Drive's Head is
/// `start`.
fn seed_holding_lease<S: Storage>(
    store: &S,
    directory: &dyn DriveDirectory,
    target: &drives::NamedDrive,
    holder: &LeaseHolder,
    start: Option<Head>,
    source: &SourceDir,
) -> anyhow::Result<Head> {
    let name = &target.name;
    eprintln!(
        "slashfs: committing {} file(s) to Drive {name:?}...",
        source_walk::file_count(source)
    );
    let head = slashfs_core::seed(store, &target.drive, source, start)?;

    // Every file reads back byte-identical before the Commit becomes the Drive's Head.
    eprintln!("slashfs: reading every file back to verify...");
    source_walk::verify_round_trip(store, &target.drive, head, source)?;

    directory
        .move_head(&target.drive.id, holder, start, head)
        .map_err(|e| match e.downcast_ref::<RelayerError>() {
            Some(RelayerError::HeadMoved { .. }) => anyhow!(
                "Drive {name:?} changed while this seed ran: another Commit moved its Head \
                 first, so this one is not part of the Drive. Run `slashfs seed` again."
            ),
            Some(RelayerError::NotLeaseHolder(_)) => anyhow!(
                "Drive {name:?} was mounted for writing somewhere else while this seed ran, so \
                 this seed is not part of the Drive"
            ),
            _ => e.context(format!("moving the Head of Drive {name:?}")),
        })?;
    Ok(head)
}

fn cmd_cat(name: &str, path: &str, network: Network) -> anyhow::Result<()> {
    let target = drives::open_signed_in(network, name)?;
    let head = drives::seeded_head(&target)?;
    let store = storage_backend::connect(network, Access::Read)?;
    let bytes = slashfs_core::cat(&store, &target.drive, head, path)?;

    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use slashfs_core::lease::{LeaseClaim, LeaseConfig, LeaseHolder};
    use slashfs_core::manifest::Location;
    use slashfs_core::storage::TxSeq;
    use slashfs_core::storage::fake::FakeStorage;

    use super::*;
    use crate::drives::testing::{FakeDirectory, MemoryKeys};

    fn folder(files: &[(&str, &[u8])]) -> SourceDir {
        let mut dir = SourceDir::new();
        for (name, bytes) in files {
            dir.insert_file(*name, bytes.to_vec());
        }
        dir
    }

    #[test]
    fn the_command_line_is_well_formed() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_command_is_named_as_it_is_typed() {
        let matches = Cli::command()
            .try_get_matches_from(["slashfs", "--json", "agent", "install", "Drive"])
            .unwrap();

        assert_eq!(command_name(&matches), "agent install");
    }

    #[test]
    fn the_network_still_follows_the_command_as_installed_launchd_jobs_give_it() {
        let cli = Cli::try_parse_from(["slashfs", "agent", "run", "--network", "mainnet", "ab12"])
            .unwrap();

        assert_eq!(cli.network, Network::Mainnet);
        assert!(!cli.json);
        assert!(matches!(
            cli.command,
            Some(Command::Agent {
                command: AgentCommand::Run { .. }
            })
        ));
    }

    #[test]
    fn every_command_takes_json_before_or_after_it() {
        let mut cli = Cli::command();
        // Global arguments reach the subcommands once the command tree is built.
        cli.build();
        let mut commands: Vec<(String, &clap::Command)> = cli
            .get_subcommands()
            .map(|c| (c.get_name().to_string(), c))
            .collect();
        let mut checked = 0;
        while let Some((path, command)) = commands.pop() {
            // clap's own `help` only prints help.
            if command.get_name() == "help" {
                continue;
            }
            let json = command.get_arguments().find(|a| a.get_id() == "json");
            assert!(
                json.is_some_and(clap::Arg::is_global_set),
                "`slashfs {path}` doesn't take --json"
            );
            checked += 1;
            commands.extend(
                command
                    .get_subcommands()
                    .map(|c| (format!("{path} {}", c.get_name()), c)),
            );
        }
        assert!(checked > 10, "only {checked} commands were checked");

        for args in [
            &["slashfs", "--json", "drive", "list"][..],
            &["slashfs", "drive", "--json", "list"],
            &["slashfs", "drive", "list", "--json"],
            &["slashfs", "agent", "install", "Drive", "--json"],
        ] {
            assert!(Cli::try_parse_from(args).unwrap().json, "{args:?}");
        }
    }

    #[test]
    fn json_and_the_network_go_before_or_after_the_command() {
        for args in [
            &["slashfs", "--json", "--network", "mainnet", "status"][..],
            &["slashfs", "status", "--json", "--network", "mainnet"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();

            assert!(cli.json, "{args:?}");
            assert_eq!(cli.network, Network::Mainnet, "{args:?}");
        }
    }

    #[test]
    fn a_usage_message_is_the_problem_on_one_line() {
        let clap_message = "error: the following required arguments were not provided:\n  \
                            <DRIVE>\n\nUsage: slashfs mount <DRIVE> [MOUNTPOINT]\n\nFor more \
                            information, try '--help'.\n";

        assert_eq!(
            usage_message(clap_message),
            "the following required arguments were not provided: <DRIVE>"
        );
    }

    #[test]
    fn json_is_asked_for_only_before_a_double_dash() {
        let args = |list: &[&str]| -> Vec<std::ffi::OsString> {
            list.iter().map(std::ffi::OsString::from).collect()
        };

        assert!(json_requested(args(&["status", "--json", "--bad"])));
        assert!(!json_requested(args(&["cat", "--", "--json"])));
    }

    #[test]
    fn after_init_and_seed_the_drive_opens_by_name_alone() {
        let (store, directory, keys) = (
            FakeStorage::new(),
            FakeDirectory::default(),
            MemoryKeys::default(),
        );
        drives::init(&directory, &keys, "Drive").unwrap();

        let head = seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"hello")]),
        )
        .unwrap();

        // What `mount` and `cat` do: the Head from the Relayer, the keys from the Keychain.
        let opened = drives::open(&directory, &keys, "Drive").unwrap();
        assert_eq!(opened.head, Some(head));
        let read = slashfs_core::cat(&store, &opened.drive, head, "a.txt").unwrap();
        assert_eq!(read, b"hello");
    }

    #[test]
    fn a_second_seed_moves_the_head_on_from_the_first() {
        let (store, directory, keys) = (
            FakeStorage::new(),
            FakeDirectory::default(),
            MemoryKeys::default(),
        );
        drives::init(&directory, &keys, "Drive").unwrap();
        let first = seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"one")]),
        )
        .unwrap();

        let second = seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"two")]),
        )
        .unwrap();

        assert_ne!(second, first);
        let opened = drives::open(&directory, &keys, "Drive").unwrap();
        assert_eq!(opened.head, Some(second));
        assert_eq!(
            slashfs_core::cat(&store, &opened.drive, second, "a.txt").unwrap(),
            b"two"
        );
    }

    #[test]
    fn a_seed_while_another_mac_holds_the_writer_lease_is_refused_and_changes_nothing() {
        let (store, directory, keys) = (
            FakeStorage::new(),
            FakeDirectory::default(),
            MemoryKeys::default(),
        );
        let made = drives::init(&directory, &keys, "Drive").unwrap();
        directory.lease_to_another_device(&made.drive.drive.id);

        let err = seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"one")]),
        )
        .unwrap_err();

        assert!(
            format!("{err:#}").contains("mounted for writing"),
            "{err:#}"
        );
        assert!(store.commits().is_empty(), "nothing was uploaded");
        assert_eq!(directory.drives()[0].head, None);
    }

    /// The fake 0G, taking its time over each Commit as a large upload does.
    struct SlowStorage(FakeStorage);

    impl Storage for SlowStorage {
        fn commit(
            &self,
            drive_id: &[u8; 32],
            packs: &[slashfs_core::pack::Pack],
        ) -> slashfs_core::Result<Vec<TxSeq>> {
            std::thread::sleep(Duration::from_millis(300));
            self.0.commit(drive_id, packs)
        }

        fn read_range(
            &self,
            tx_seq: TxSeq,
            offset: u64,
            length: u64,
        ) -> slashfs_core::Result<Vec<u8>> {
            self.0.read_range(tx_seq, offset, length)
        }
    }

    #[test]
    fn a_seed_renews_its_writer_lease_for_as_long_as_it_runs() {
        let (store, directory, keys) = (
            SlowStorage(FakeStorage::new()),
            FakeDirectory::default(),
            MemoryKeys::default(),
        );
        drives::init(&directory, &keys, "Drive").unwrap();
        let lease = LeaseConfig {
            renew_every: Duration::from_millis(50),
            ..LeaseConfig::default()
        };

        seed_renewing_every(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"one")]),
            &lease,
        )
        .unwrap();

        // The claim it started with, and a renewal every 50 ms of the 300 ms upload.
        assert!(
            directory.lease_claims() >= 4,
            "{}",
            directory.lease_claims()
        );
    }

    #[test]
    fn a_seed_lets_go_of_the_writer_lease_once_it_is_done() {
        let (store, directory, keys) = (
            FakeStorage::new(),
            FakeDirectory::default(),
            MemoryKeys::default(),
        );
        let made = drives::init(&directory, &keys, "Drive").unwrap();

        seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"one")]),
        )
        .unwrap();

        assert_eq!(directory.lease_holder(&made.drive.drive.id), None);
    }

    /// The Relayer as a seed sees it when another Commit moves the Head to `winner` right
    /// after the seed claims the Writer Lease.
    struct RacedDirectory<'a> {
        inner: &'a FakeDirectory,
        winner: Head,
    }

    impl DriveDirectory for RacedDirectory<'_> {
        fn list(&self) -> anyhow::Result<slashfs_core::relayer::DriveListing> {
            self.inner.list()
        }

        fn create(&self, drive_id: &[u8; 32], wrapped_key: &[u8]) -> anyhow::Result<()> {
            self.inner.create(drive_id, wrapped_key)
        }

        fn move_head(
            &self,
            drive_id: &[u8; 32],
            holder: &LeaseHolder,
            expected: Option<Head>,
            head: Head,
        ) -> anyhow::Result<()> {
            self.inner.move_head(drive_id, holder, expected, head)
        }

        fn claim_lease(
            &self,
            drive_id: &[u8; 32],
            holder: &LeaseHolder,
            take_over: bool,
        ) -> anyhow::Result<LeaseClaim> {
            let claim = self.inner.claim_lease(drive_id, holder, take_over)?;
            self.inner
                .move_behind_the_clients_back(drive_id, self.winner);
            Ok(claim)
        }

        fn release_lease(&self, drive_id: &[u8; 32], holder: &LeaseHolder) -> anyhow::Result<()> {
            self.inner.release_lease(drive_id, holder)
        }
    }

    #[test]
    fn a_seed_that_another_commit_beat_to_the_head_is_refused_and_leaves_the_winner() {
        let (store, directory, keys) = (
            FakeStorage::new(),
            FakeDirectory::default(),
            MemoryKeys::default(),
        );
        drives::init(&directory, &keys, "Drive").unwrap();
        seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"one")]),
        )
        .unwrap();
        let winner = Head {
            root: Location {
                tx_seq: TxSeq(999),
                offset: 0,
                length: 120,
            },
        };
        let raced = RacedDirectory {
            inner: &directory,
            winner,
        };

        let err = seed_into(
            &store,
            &raced,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"two")]),
        )
        .unwrap_err();

        assert!(
            format!("{err:#}").contains("another Commit moved its Head"),
            "{err:#}"
        );
        let opened = drives::open(&directory, &keys, "Drive").unwrap();
        assert_eq!(opened.head, Some(winner));
    }
}
