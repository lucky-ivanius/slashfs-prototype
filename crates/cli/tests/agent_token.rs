use std::process::Command;

/// A well-formed Agent token; nothing here reaches a Coordinator with it
const TOKEN: &str = "sfagent1_AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh9ha190ZXN0X2NsaQ";

#[test]
fn every_command_that_needs_an_account_refuses_an_agent_token() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path().to_str().unwrap();
    for args in [
        &["login"][..],
        &["login", "--no-browser"],
        &["logout"],
        &["recovery-key", "show"],
        &["recovery-key", "restore"],
        &["drives", "create", "x"],
        &["-w", "team", "drives", "create", "x"],
        &["drives", "seed", "x", dir],
        &["-y", "drives", "seed", "x", dir],
        &["drives", "seed", "--dry-run", "x", dir],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_slashfs"))
            .args(args)
            .env("SLASHFS_AGENT_TOKEN", TOKEN)
            // Without `open` on the PATH, a `login` that doesn't refuse can't open a browser
            .env("PATH", "")
            .env("SLASHFS_CLERK_ISSUER", "https://clerk.never-used.invalid")
            .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
            .env("SLASHFS_COORDINATOR_URL", "http://127.0.0.1:9")
            .env_remove("SLASHFS_NETWORK")
            .env_remove("SLASHFS_WORKSPACE")
            .output()
            .expect("run slashfs");

        assert!(!output.status.success(), "{args:?} succeeded");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("needs your account"), "{args:?}: {stderr}");
        assert!(
            stderr.contains("unset SLASHFS_AGENT_TOKEN"),
            "{args:?}: {stderr}"
        );
        assert!(output.stdout.is_empty(), "{args:?} printed to stdout");
    }
}

#[test]
fn whoami_with_an_agent_token_says_it_is_an_agent() {
    let output = Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .arg("whoami")
        .env("SLASHFS_AGENT_TOKEN", TOKEN)
        .env("SLASHFS_NETWORK", "testnet")
        .env("SLASHFS_COORDINATOR_URL", "http://127.0.0.1:9")
        .output()
        .expect("run slashfs");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("Agent"), "{stdout}");
    assert!(stdout.contains("Network:    0G testnet"), "{stdout}");
}
