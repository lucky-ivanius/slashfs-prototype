//! The storage backend the CLI seeds into and reads from.
//!
//! Issue #5 ships the engine and its in-RAM fake 0G. The persistent 0G backend that would
//! let `seed` in one process and `cat` in another share Pack content needs the official
//! 0G Rust SDK. That SDK cannot be a dependency of this workspace: it pulls a yanked
//! transitive crate (`core2`) that fails Cargo's lockfile resolution, which would break
//! the repo-wide `cargo build`/CI checks (AGENTS.md). The Phase 0 spikes sidestepped this
//! by living outside the workspace, and wiring a persistent 0G backend in the same way is
//! the natural follow-up (it is what issues #6/#7 build on).
//!
//! So for now the CLI uses the in-RAM [`FakeStorage`]. `seed` exercises the whole engine
//! path end to end and self-verifies the round-trip within one process; a cross-process
//! `cat` reports that it needs the persistent backend rather than silently failing.

use proofs_core::storage::fake::FakeStorage;

/// A 0G network preset (SPEC §2). Accepted now so the flag is stable once the persistent
/// backend lands; the in-RAM store ignores it.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Network {
    /// 0G-Galileo testnet (development).
    Galileo,
    /// 0G mainnet (alpha).
    Mainnet,
}

/// The storage backend in use. Currently always the in-RAM fake.
pub type Backend = FakeStorage;

/// Creates the backend for a run.
#[must_use]
pub fn connect() -> Backend {
    FakeStorage::new()
}
