//! The `proofs` command-line client (SPEC §4.1).

use clap::Parser;

/// proofs: a zero-disk virtual drive backed by 0G Storage.
#[derive(Parser)]
#[command(name = "proofs", version)]
struct Cli {}

fn main() {
    Cli::parse();
}
