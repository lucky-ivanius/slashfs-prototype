use std::process::{Command, Output};

fn not_signed_in(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(args)
        .env(
            "SLASHFS_CLERK_ISSUER",
            "https://clerk.never-signed-in.invalid",
        )
        .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
        .env("SLASHFS_COORDINATOR_URL", "http://127.0.0.1:9")
        .env_remove("SLASHFS_AGENT_TOKEN")
        .env_remove("SLASHFS_NETWORK")
        .env_remove("SLASHFS_WORKSPACE")
        .output()
        .expect("run slashfs")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
#[cfg(target_os = "macos")]
fn every_command_that_needs_the_coordinator_says_to_log_in_first() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let dir = dir.path().to_str().unwrap();
    for args in [
        &["drives", "list"][..],
        &["-w", "personal", "drives", "list"],
        &["drives", "get", "my-docs"],
        &["drives", "get", "cafe0123"],
        &["drives", "create", "Photos"],
        &["-w", "team", "drives", "create", "Photos"],
        &["drives", "seed", "my-docs", dir],
        &["-y", "drives", "seed", "my-docs", dir],
        &["drives", "seed", "--dry-run", "my-docs", dir],
        &["whoami"],
        &["recovery-key", "show"],
        &["recovery-key", "restore"],
    ] {
        let output = not_signed_in(args);

        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = stderr(&output);
        assert!(stderr.contains("slashfs login"), "{args:?}: {stderr}");
        assert!(!stderr.contains("committing"), "{args:?}: {stderr}");
        assert!(!stderr.contains("dry run"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?} printed to stdout");
    }
}

#[test]
fn a_name_that_cannot_be_a_drive_name_is_refused_before_signing_in() {
    for name in ["a/b", ".hidden", "", " edge"] {
        let output = not_signed_in(&["drives", "create", name]);

        assert!(!output.status.success(), "{name:?} succeeded");
        let stderr = stderr(&output);
        assert!(
            stderr.contains("can't be a Drive name"),
            "{name:?}: {stderr}"
        );
        assert!(!stderr.contains("slashfs login"), "{name:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{name:?} printed to stdout");
    }
}

#[test]
fn a_reference_that_cannot_name_a_drive_is_refused_before_signing_in() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_str().unwrap();
    for args in [
        &["drives", "get", "../x"][..],
        &["drives", "get", "My Docs"],
        &["drives", "get", ""],
        &["drives", "seed", "../x", dir],
        &["drives", "seed", "--dry-run", "../x", dir],
        &["mount", "../x"],
    ] {
        let output = not_signed_in(args);

        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = stderr(&output);
        assert!(stderr.contains("can't name a Drive"), "{args:?}: {stderr}");
        assert!(stderr.contains("its ID or its Slug"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?} printed to stdout");
    }
}

#[test]
fn a_workspace_reference_that_cannot_name_one_is_refused_before_signing_in() {
    for args in [
        &["-w", "../ws", "drives", "list"][..],
        &["drives", "get", "my-docs", "--workspace", "a b"],
        &["-w", "a/b", "drives", "create", "Photos"],
        &["-w", "../ws", "mount", "my-docs"],
    ] {
        let output = not_signed_in(args);

        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = stderr(&output);
        assert!(
            stderr.contains("can't name a Workspace"),
            "{args:?}: {stderr}"
        );
        assert!(output.stdout.is_empty(), "{args:?} printed to stdout");
    }
}

#[test]
fn seed_on_a_missing_directory_fails_cleanly() {
    for args in [
        &["drives", "seed", "my-docs", "/no/such/directory/here"][..],
        &[
            "drives",
            "seed",
            "--dry-run",
            "my-docs",
            "/no/such/directory/here",
        ],
    ] {
        let output = not_signed_in(args);

        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = stderr(&output);
        assert!(stderr.starts_with("slashfs:"), "{args:?}: {stderr}");
        assert!(
            stderr.contains("/no/such/directory/here"),
            "{args:?}: {stderr}"
        );
        assert!(!stderr.contains("slashfs login"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?} printed to stdout");
    }
}

#[test]
fn seed_of_a_file_says_it_is_not_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.txt");
    std::fs::write(&file, b"a").unwrap();

    let output = not_signed_in(&["drives", "seed", "my-docs", file.to_str().unwrap()]);

    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(stderr.contains("is not a directory"), "{stderr}");
    assert!(output.stdout.is_empty());
}
