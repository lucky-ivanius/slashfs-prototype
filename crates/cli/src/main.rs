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
//! The backend is the in-RAM fake 0G for now; see [`storage_backend`] for why the
//! persistent 0G backend is a follow-up. Because the fake does not outlive the process,
//! `seed` verifies the round-trip in the same run, and a cross-process `cat` reports that
//! it needs the persistent backend.

mod head_codec;
mod source_walk;
mod storage_backend;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// proofs: a zero-disk virtual drive backed by 0G Storage.
#[derive(Parser)]
#[command(name = "proofs", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Commit a local folder as one Drive, verify the round-trip, and print its Head.
    Seed {
        /// The folder to seed. It is only read, never written.
        dir: PathBuf,

        /// 0G network to target (recorded for when the persistent backend lands).
        #[arg(long, value_enum, default_value_t = storage_backend::Network::Galileo)]
        network: storage_backend::Network,
    },

    /// Read a file back from a Drive and write it to stdout.
    Cat {
        /// The Head printed by `seed`.
        head: String,

        /// Slash-separated path of the file within the Drive.
        path: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => ExitCode::SUCCESS, // `proofs --version` / `--help` handled by clap.
        Some(Command::Seed { dir, network }) => run(|| cmd_seed(&dir, network)),
        Some(Command::Cat { head, path }) => run(|| cmd_cat(&head, &path)),
    }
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

fn cmd_seed(dir: &std::path::Path, _network: storage_backend::Network) -> anyhow::Result<()> {
    let source = source_walk::read_dir(dir)?;
    let files = source_walk::file_count(&source);

    let store = storage_backend::connect();
    let head = proofs_core::seed(&store, &source, None)?;

    // Prove the first promise of the issue: every file reads back byte-identical.
    source_walk::verify_round_trip(&store, &head, &source)?;

    println!("{}", head_codec::encode(&head));
    eprintln!(
        "proofs: seeded and verified {files} file(s) across {} Pack(s). \
         The Head above is valid within this process; a persistent 0G backend \
         (follow-up) is needed to `cat` it from a separate run.",
        store.pack_count()
    );
    Ok(())
}

fn cmd_cat(head: &str, path: &str) -> anyhow::Result<()> {
    // Validate the Head so the error is about the backend, not a malformed Head.
    let _head = head_codec::decode(head)?;
    let _ = path;
    anyhow::bail!(
        "cross-process `cat` needs the persistent 0G backend, which is a follow-up \
         (the in-RAM store does not outlive `seed`). `seed` already verifies the \
         read path end to end within its own run."
    )
}
