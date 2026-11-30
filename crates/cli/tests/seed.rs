//! CLI tests for `slashfs init`, `recover`, `seed` and `cat`. They run without the network:
//! each one stops at a check that fails before any call. The flows themselves are tested
//! in the binary's unit tests against a fake Coordinator and Keychain, and for real on Galileo
//! by the smoke test script `scripts/galileo-smoke.sh`. The commands are the macOS CLI's
//! only.

#![cfg(target_os = "macos")]

use std::process::{Command, Output};

/// Runs `slashfs` signed in to nothing: the Clerk app is one nobody has signed in to, so no
/// Keychain session exists for it, and the Coordinator URL is unroutable. A command that needs
/// a sign-in must stop before calling anything.
fn not_signed_in(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(args)
        .env(
            "SLASHFS_CLERK_ISSUER",
            "https://clerk.never-signed-in.invalid",
        )
        .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
        .env("SLASHFS_COORDINATOR_URL", "http://127.0.0.1:9")
        .output()
        .expect("run slashfs")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn every_command_that_needs_the_coordinator_says_to_log_in_first() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_str().unwrap();
    for args in [
        &["init"][..],
        &["init", "Photos"],
        &["recover"],
        &["seed", "Drive", dir],
        &["cat", "Drive", "a.txt"],
    ] {
        let output = not_signed_in(args);

        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = stderr(&output);
        assert!(stderr.contains("slashfs login"), "{args:?}: {stderr}");
        assert!(!stderr.contains("committing"), "{args:?}: {stderr}");
        // Nothing secret reaches the terminal without a sign-in.
        assert!(output.stdout.is_empty(), "{args:?} printed to stdout");
    }
}

#[test]
fn a_name_that_cannot_be_a_drive_name_is_refused_before_signing_in() {
    for args in [
        &["init", "a/b"][..],
        &["seed", ".hidden", "."],
        &["cat", "", "a.txt"],
    ] {
        let output = not_signed_in(args);

        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = stderr(&output);
        assert!(
            stderr.contains("can't be a Drive name"),
            "{args:?}: {stderr}"
        );
    }
}

#[test]
fn seed_on_a_missing_directory_fails_cleanly() {
    let output = not_signed_in(&["seed", "Drive", "/no/such/directory/here"]);

    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(stderr.starts_with("slashfs:"), "stderr: {stderr}");
    assert!(
        stderr.contains("/no/such/directory/here"),
        "stderr: {stderr}"
    );
}

#[test]
fn signing_in_to_a_network_that_is_not_set_up_names_the_overrides() {
    let output = Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(["login", "--network", "mainnet"])
        .env_remove("SLASHFS_CLERK_ISSUER")
        .env_remove("SLASHFS_CLERK_CLIENT_ID")
        .env_remove("SLASHFS_COORDINATOR_URL")
        .output()
        .expect("run slashfs login");

    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(stderr.contains("SLASHFS_CLERK_ISSUER"), "stderr: {stderr}");
}
