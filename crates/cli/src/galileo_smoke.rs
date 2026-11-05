//! The Galileo smoke test (ADR-0007): a real `proofs seed` then `proofs cat` against 0G
//! Galileo, paid for by the dev Relayer.
//!
//! It is `#[ignore]`d, so `cargo test --workspace` skips it. To run it by hand, set
//! `PROOFS_SMOKE_REFRESH_TOKEN` (see below) and run, from the repo root:
//!
//! ```sh
//! cargo test -p proofs-cli -- --ignored
//! ```
//!
//! A hand run may spend the token the nightly run uses (see the rotation note below).
//!
//! The nightly workflow `.github/workflows/galileo-smoke.yml` runs it too, never on pull
//! requests or pushes.
//!
//! # Sign-in
//!
//! The Relayer only accepts a Clerk access token from the proofs CLI's Galileo Clerk app.
//! The test signs in as a Clerk test account with the refresh token in the environment
//! variable `PROOFS_SMOKE_REFRESH_TOKEN`, which the workflow fills from the repo Actions
//! secret of the same name. It gets an access token through the client's own refresh path
//! ([`sign_in::access_token`](crate::sign_in::access_token)), from an in-memory session
//! store. It never reads or writes the macOS Keychain, so a developer's own session is left
//! alone.
//!
//! Clerk refresh tokens do not expire, but Clerk may rotate one when it is used. If the
//! refresh hands back a different refresh token, the secret is likely dead after this run,
//! and the test prints a warning. To refresh the secret, sign in with `proofs login` as the
//! test account, then run:
//!
//! ```sh
//! security find-generic-password -s dev.proofs.session -w | jq -r .refresh_token \
//!   | gh secret set PROOFS_SMOKE_REFRESH_TOKEN --repo 0verlabs/proofs
//! ```
//!
//! Then run `proofs login` again as yourself, so that nothing on your Mac spends the
//! copied token. CI never writes the secret back.
//!
//! The 0G backend owns a Tokio runtime and blocks on it, so the test is a plain `#[test]`.

use std::cell::RefCell;
use std::io::Write;
use std::path::Path;

use anyhow::Result;

use crate::head_codec;
use crate::sign_in::{Session, SessionStore};
use crate::storage_backend::Network;

/// The environment variable, and the repo Actions secret, holding the test account's
/// Clerk refresh token.
const REFRESH_TOKEN_ENV: &str = "PROOFS_SMOKE_REFRESH_TOKEN";

/// How to put a live refresh token back into the secret.
const REFRESH_RECIPE: &str = "sign in with `proofs login` as the smoke-test account, then run \
     `security find-generic-password -s dev.proofs.session -w | jq -r .refresh_token \
     | gh secret set PROOFS_SMOKE_REFRESH_TOKEN --repo 0verlabs/proofs`";

/// One 0G segment, the unit storage nodes store and serve.
const SEGMENT_SIZE: usize = 256 * 1024;

/// One session held in memory, answered for any Clerk app. It stands in for the Keychain.
struct MemorySession(RefCell<Session>);

impl MemorySession {
    /// A session whose access token has already expired, so the first Commit refreshes it.
    fn expired(refresh_token: String) -> Self {
        Self(RefCell::new(Session {
            access_token: String::new(),
            refresh_token: Some(refresh_token),
            expires_at: 0,
        }))
    }

    fn refresh_token(&self) -> Option<String> {
        self.0.borrow().refresh_token.clone()
    }
}

impl SessionStore for MemorySession {
    fn load(&self, _key: &str) -> Result<Option<Session>> {
        Ok(Some(self.0.borrow().clone()))
    }

    fn save(&self, _key: &str, session: &Session) -> Result<()> {
        *self.0.borrow_mut() = session.clone();
        Ok(())
    }
}

/// The files the test seeds, as `(slash-separated path, bytes)`: a tiny one, one that
/// spans several segments and a few Chunks, and a nested one. About 2.5 MiB in all, so
/// each run costs little of the dev Relayer's quota.
fn sample_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("tiny.txt", b"hello from the proofs smoke test\n".to_vec()),
        ("several-chunks.bin", varied_bytes(10 * SEGMENT_SIZE + 1)),
        ("nested/dir/small.dat", varied_bytes(1500)),
    ]
}

/// Deterministic bytes with no repeating pattern (xorshift64), so FastCDC finds Chunk
/// boundaries the way it would in real content.
fn varied_bytes(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

/// Writes `files` into `root`.
fn write_tree(root: &Path, files: &[(&str, Vec<u8>)]) {
    for (path, bytes) in files {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create a fixture folder");
        }
        std::fs::write(path, bytes).expect("write a fixture file");
    }
}

/// Warns if Clerk rotated the refresh token, which likely leaves the secret dead.
///
/// The warning goes straight to the process's stdout (in GitHub Actions, as a `::warning::`
/// workflow command) or stderr, not through `println!`, so the test harness does not
/// swallow it when the test passes.
fn warn_if_rotated(sessions: &MemorySession, given: &str) {
    if sessions.refresh_token().as_deref() == Some(given) {
        return;
    }
    let message = format!(
        "Clerk rotated the refresh token in {REFRESH_TOKEN_ENV}, so the stored secret is \
         likely dead after this run. To refresh it, {REFRESH_RECIPE}."
    );
    // Best effort: a warning that cannot be written must not fail the run.
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        let _ = writeln!(
            std::io::stdout(),
            "::warning title=Galileo smoke test::{message}"
        );
    } else {
        let _ = writeln!(std::io::stderr(), "warning: {message}");
    }
}

#[test]
#[ignore = "commits to 0G Galileo through the dev Relayer; needs PROOFS_SMOKE_REFRESH_TOKEN"]
fn seeding_a_folder_to_galileo_reads_every_file_back_byte_identical() {
    let refresh_token = std::env::var(REFRESH_TOKEN_ENV)
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| {
            panic!(
                "{REFRESH_TOKEN_ENV} is not set. The Galileo smoke test signs in with the \
                 Clerk refresh token of the smoke-test account, kept in the repo Actions \
                 secret {REFRESH_TOKEN_ENV}. Set the variable to that token to run it."
            )
        });
    let sessions = MemorySession::expired(refresh_token.clone());
    let files = sample_files();
    let tree = tempfile::tempdir().expect("temp dir");
    write_tree(tree.path(), &files);

    // `proofs seed <dir>`, which also reads every file back through the same backend.
    let seeded = crate::seed_dir(tree.path(), Network::Galileo, &sessions);
    warn_if_rotated(&sessions, &refresh_token);
    let (head, count) = seeded.unwrap_or_else(|e| {
        let error = format!("{e:#}");
        let hint = if error.contains("proofs login") {
            format!(" Clerk refused {REFRESH_TOKEN_ENV}; to replace it, {REFRESH_RECIPE}.")
        } else {
            String::new()
        };
        panic!("seeding to Galileo failed: {error}.{hint}")
    });
    assert_eq!(count, files.len(), "seed counted the wrong number of files");

    // `proofs cat <head> <path>` for each file, as separate runs would: from the Head's
    // text form, on a fresh read-only backend, with no sign-in.
    let head = head_codec::encode(&head);
    for (i, (path, want)) in files.iter().enumerate() {
        let got = crate::cat_file(&head, path, Network::Galileo)
            .unwrap_or_else(|e| panic!("reading file {i} back failed: {e:#}"));
        assert!(
            got == *want,
            "file {i} read back as {} bytes that differ from the {} seeded",
            got.len(),
            want.len()
        );
    }
}

#[test]
fn the_sample_folder_spans_several_segments_and_a_few_chunks() {
    let files = sample_files();
    let (_, big) = &files[1];

    assert!(big.len() > SEGMENT_SIZE, "{} bytes", big.len());
    let chunks = proofs_core::chunk::chunk_file(big).len();
    assert!((2..=6).contains(&chunks), "{chunks} Chunks");
    assert!(files.iter().any(|(path, _)| path.contains('/')));
}
