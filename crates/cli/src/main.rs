//! The `proofs` command-line client (SPEC §4.1).
//!
//! Issue #5 adds the first end-to-end path through the engine, with no mount yet:
//!
//! - `proofs seed <dir>` chunks, encrypts, Packs and commits a local folder as one Drive,
//!   then reads every file back to prove the round-trip, and prints the Drive's Head.
//! - `proofs cat <head> <path>` reads a file back from the Drive and writes it to stdout.
//!
//! The Head lives in a local dev setting (it is printed, then passed back in) until the
//! Relayer stores it (a later issue). Drive *content* never touches local disk (SPEC §1):
//! the source directory is only ever read, and `cat` output goes to stdout.
//!
//! Issue #6 adds the read-only mount:
//!
//! - `proofs mount <head> [mountpoint]` mounts the Drive read-only over loopback NFS and
//!   serves it until it is unmounted. Files stream from 0G as they are read.
//! - `proofs unmount [mountpoint]` unmounts it.
//!
//! Issue #7 moves payment to the Relayer:
//!
//! - `proofs login` signs in with Clerk in the browser and keeps the session in the macOS
//!   Keychain. `seed` then needs no wallet or private key; the Relayer pays (SPEC §4.2).
//!
//! Every command defaults to 0G Galileo, so `cat` and `mount` can read a Drive in a
//! separate run from the `seed` that made it. See [`storage_backend`] for the networks and
//! the services each one uses.

#[cfg(test)]
mod galileo_smoke;
mod head_codec;
mod mount_cmd;
mod sign_in;
mod source_walk;
mod storage_backend;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use storage_backend::{Access, Network};

/// proofs: a zero-disk virtual drive backed by 0G Storage.
#[derive(Parser)]
#[command(name = "proofs", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in with your invited account, so the Relayer pays for your Commits.
    ///
    /// Opens the sign-in page in your browser and waits for you to finish. The session is
    /// kept in the macOS Keychain.
    Login {
        /// The network to sign in for. Each 0G network has its own Relayer.
        #[arg(long, value_enum, default_value_t = Network::Galileo)]
        network: Network,
    },

    /// Commit a local folder as one Drive, verify the round-trip, and print its Head.
    Seed {
        /// The folder to seed. It is only read, never written.
        dir: PathBuf,

        /// Where to commit the Drive. 0G networks need `proofs login` first; the Relayer
        /// pays.
        #[arg(long, value_enum, default_value_t = Network::Galileo)]
        network: Network,
    },

    /// Read a file back from a Drive and write it to stdout.
    Cat {
        /// The Head printed by `seed`.
        head: String,

        /// Slash-separated path of the file within the Drive.
        path: String,

        /// The network the Drive was seeded to.
        #[arg(long, value_enum, default_value_t = Network::Galileo)]
        network: Network,
    },

    /// Mount a Drive read-only and serve it until it is unmounted.
    ///
    /// Runs in the foreground. Unmount with `proofs unmount` from another terminal, by
    /// ejecting the Drive in Finder, or with Ctrl-C here.
    Mount {
        /// The Head printed by `seed`.
        head: String,

        /// An empty folder to mount the Drive on. Created if missing. Defaults to
        /// `~/Proofs/<first 8 hex digits of the Drive ID>`.
        mountpoint: Option<PathBuf>,

        /// The network the Drive was seeded to.
        #[arg(long, value_enum, default_value_t = Network::Galileo)]
        network: Network,
    },

    /// Unmount a mounted Drive, or every mounted Drive if no mountpoint is given.
    Unmount {
        /// Where the Drive is mounted.
        mountpoint: Option<PathBuf>,

        /// Unmount even if files are open on the Drive; reads of them then fail.
        #[arg(long)]
        force: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => ExitCode::SUCCESS, // `proofs --version` / `--help` handled by clap.
        Some(Command::Login { network }) => run(|| cmd_login(network)),
        Some(Command::Seed { dir, network }) => run(|| cmd_seed(&dir, network)),
        Some(Command::Cat {
            head,
            path,
            network,
        }) => run(|| cmd_cat(&head, &path, network)),
        Some(Command::Mount {
            head,
            mountpoint,
            network,
        }) => run(|| {
            init_logging();
            mount_cmd::mount(&head, mountpoint, network)
        }),
        Some(Command::Unmount { mountpoint, force }) => {
            run(|| mount_cmd::unmount(mountpoint, force))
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
            eprintln!("proofs: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_login(network: Network) -> anyhow::Result<()> {
    let services = storage_backend::Services::for_network(network)?;
    sign_in::login(&services.clerk, &sign_in::Keychain, |url| {
        eprintln!(
            "proofs: opening your browser to sign in. If it does not open, visit:\n\n  {url}\n"
        );
        sign_in::open_in_browser(url)
    })?;
    eprintln!("proofs: signed in for {}.", network.label());
    Ok(())
}

fn cmd_seed(dir: &std::path::Path, network: Network) -> anyhow::Result<()> {
    let (head, files) = seed_dir(dir, network, &sign_in::Keychain)?;

    println!("{}", head_codec::encode(&head));
    let hint = match network {
        Network::Memory => {
            "The in-memory store is gone once this process exits, so this Head cannot be \
             read from another run."
        }
        Network::Galileo | Network::Mainnet => {
            "Read a file back with `proofs cat <head> <path>`. The Head holds the Drive Key, \
             so keep it private."
        }
    };
    eprintln!(
        "proofs: seeded and verified {files} file(s) on {}. {hint}",
        network.label()
    );
    Ok(())
}

/// What `seed` does before it prints anything: reads `dir`, commits it as one Drive (signed
/// in with the session in `sessions` on a 0G network), and reads every file back to check
/// the round-trip. Returns the Drive's Head and how many files it holds.
fn seed_dir(
    dir: &std::path::Path,
    network: Network,
    sessions: &dyn sign_in::SessionStore,
) -> anyhow::Result<(proofs_core::Head, usize)> {
    let source = source_walk::read_dir(dir)?;
    let files = source_walk::file_count(&source);

    let store = storage_backend::connect(network, Access::Write(sessions))?;
    eprintln!(
        "proofs: committing {files} file(s) to {}...",
        network.label()
    );
    let head = proofs_core::seed(&store, &source, None)?;

    // Prove the first promise of the issue: every file reads back byte-identical.
    eprintln!("proofs: reading every file back to verify...");
    source_walk::verify_round_trip(&store, &head, &source)?;
    Ok((head, files))
}

fn cmd_cat(head: &str, path: &str, network: Network) -> anyhow::Result<()> {
    let bytes = cat_file(head, path, network)?;
    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

/// What `cat` does before it writes to stdout: reads the file at `path` from the Drive the
/// encoded `head` names.
fn cat_file(head: &str, path: &str, network: Network) -> anyhow::Result<Vec<u8>> {
    let head = head_codec::decode(head)?;
    anyhow::ensure!(
        network != Network::Memory,
        "the in-memory store does not outlive `seed`, so there is nothing to read; \
         seed to a 0G network instead"
    );
    let store = storage_backend::connect(network, Access::Read)?;
    Ok(proofs_core::cat(&store, &head, path)?)
}
