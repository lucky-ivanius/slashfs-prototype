//! CLI tests for `proofs seed` (issue #5). `seed` reads a real directory, runs the whole
//! engine path against the in-RAM 0G, and verifies the round-trip in-process.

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
        .output()
        .expect("run proofs seed");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("proofs:"), "stderr: {stderr}");
}
