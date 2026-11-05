//! CLI tests for `proofs seed` and `proofs cat` (issue #5). They run without the network:
//! `seed` goes to the in-memory store, and the 0G paths are only exercised up to the
//! checks that fail before any network call.

use std::fs;
use std::process::Command;

use tempfile::tempdir;

/// Writes a small tree of mixed files into a temp dir and returns its path.
fn sample_tree() -> tempfile::TempDir {
    let dir = tempdir().expect("temp dir");
    let root = dir.path();
    fs::write(root.join("tiny.txt"), b"hello").unwrap();
    // A few MiB of varied bytes so chunking produces several Chunks.
    let big: Vec<u8> = (0..3_000_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    fs::write(root.join("big.bin"), &big).unwrap();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("sub").join("nested.dat"), vec![42u8; 1500]).unwrap();
    dir
}

#[test]
fn seed_prints_a_head_and_verifies_the_round_trip() {
    let tree = sample_tree();
    let output = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .arg("seed")
        .arg(tree.path())
        .args(["--network", "memory"])
        .output()
        .expect("run proofs seed");

    assert!(
        output.status.success(),
        "seed failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // stdout is the Head: 88 bytes hex-encoded = 176 hex chars.
    let head = String::from_utf8_lossy(&output.stdout);
    let head = head.trim();
    assert_eq!(head.len(), 176, "unexpected Head: {head:?}");
    assert!(head.chars().all(|c| c.is_ascii_hexdigit()));

    // The summary mentions the verified round-trip.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("verified"), "stderr: {stderr}");
}

#[test]
fn seed_on_a_missing_directory_fails_cleanly() {
    let output = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .arg("seed")
        .arg("/no/such/directory/here")
        .args(["--network", "memory"])
        .output()
        .expect("run proofs seed");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("proofs:"), "stderr: {stderr}");
}

#[test]
fn seeding_to_0g_without_signing_in_says_to_log_in_and_needs_no_wallet() {
    let tree = sample_tree();
    let output = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .arg("seed")
        .arg(tree.path())
        // A Clerk app nobody has signed in to, so no Keychain session exists for it. The
        // Relayer URL is unroutable: the run must stop before calling anything.
        .env(
            "PROOFS_CLERK_ISSUER",
            "https://clerk.never-signed-in.invalid",
        )
        .env("PROOFS_CLERK_CLIENT_ID", "proofs-cli-test")
        .env("PROOFS_RELAYER_URL", "http://127.0.0.1:9")
        .output()
        .expect("run proofs seed");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("proofs login"), "stderr: {stderr}");
    assert!(!stderr.contains("committing 3 file"), "stderr: {stderr}");
}

#[test]
fn signing_in_to_a_network_that_is_not_set_up_names_the_overrides() {
    let output = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .args(["login", "--network", "mainnet"])
        .env_remove("PROOFS_CLERK_ISSUER")
        .env_remove("PROOFS_CLERK_CLIENT_ID")
        .env_remove("PROOFS_RELAYER_URL")
        .output()
        .expect("run proofs login");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("PROOFS_CLERK_ISSUER"), "stderr: {stderr}");
}

#[test]
fn cat_rejects_a_malformed_head_before_connecting() {
    let output = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .args(["cat", "not-a-head", "a.txt"])
        .output()
        .expect("run proofs cat");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Head"), "stderr: {stderr}");
}

#[test]
fn cat_from_the_in_memory_store_explains_why_it_cannot_work() {
    let head = "00".repeat(88);
    let output = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .args(["cat", &head, "a.txt", "--network", "memory"])
        .output()
        .expect("run proofs cat");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not outlive"), "stderr: {stderr}");
}

/// The whole Relayer path on Galileo: `seed` with no wallet, paid for by the dev Relayer,
/// then `cat` in a separate process. Needs a `proofs login` session for Galileo (and the
/// PROOFS_* overrides while the built-in addresses are placeholders), so it runs by hand:
///
/// ```sh
/// cargo test -p proofs-cli --test seed -- --ignored
/// ```
#[test]
#[ignore = "needs `proofs login` for Galileo, a deployed dev Relayer, and the network"]
fn seeding_to_galileo_through_the_relayer_reads_back_in_another_process() {
    let tree = sample_tree();
    let seeded = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .arg("seed")
        .arg(tree.path())
        .output()
        .expect("run proofs seed");
    assert!(
        seeded.status.success(),
        "seed failed: {}",
        String::from_utf8_lossy(&seeded.stderr)
    );
    let head = String::from_utf8(seeded.stdout).unwrap();

    let read = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .args(["cat", head.trim(), "sub/nested.dat"])
        .output()
        .expect("run proofs cat");

    assert!(
        read.status.success(),
        "cat failed: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert_eq!(read.stdout, vec![42u8; 1500]);
}
