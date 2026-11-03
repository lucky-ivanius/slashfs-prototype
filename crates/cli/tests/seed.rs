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
fn seeding_to_0g_without_a_dev_wallet_key_names_the_variable() {
    let tree = sample_tree();
    let output = Command::new(env!("CARGO_BIN_EXE_proofs"))
        .arg("seed")
        .arg(tree.path())
        .env_remove("PROOFS_DEV_WALLET_KEY")
        .output()
        .expect("run proofs seed");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("PROOFS_DEV_WALLET_KEY"), "stderr: {stderr}");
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
