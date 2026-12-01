use std::process::{Command, Output};

fn slashfs(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(args)
        .env(
            "SLASHFS_CLERK_ISSUER",
            "https://clerk.never-signed-in.invalid",
        )
        .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
        .env("SLASHFS_COORDINATOR_URL", "http://127.0.0.1:9")
        .env_remove("SLASHFS_AGENT_TOKEN")
        .output()
        .expect("run slashfs")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn mount_refuses_a_drive_name_that_cannot_be_a_folder() {
    let output = slashfs(&["mount", "../escape"]);

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("can't be a Drive name"),
        "stderr: {}",
        stderr(&output)
    );
}

#[test]
fn mount_takes_testnet_or_mainnet_as_the_network() {
    for network in ["testnet", "mainnet"] {
        let output = slashfs(&["mount", "--network", network, "../escape"]);

        assert!(
            stderr(&output).contains("can't be a Drive name"),
            "{network}: {}",
            stderr(&output)
        );
    }

    let output = slashfs(&["mount", "--network", "galileo", "Drive"]);

    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(stderr.contains("invalid value 'galileo'"), "{stderr}");
    assert!(stderr.contains("testnet"), "{stderr}");
}

#[test]
#[cfg(target_os = "macos")]
fn mount_without_signing_in_says_to_log_in() {
    let mountpoint = tempfile::tempdir().unwrap();
    let output = slashfs(&["mount", "Drive", mountpoint.path().to_str().unwrap()]);

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("slashfs login"),
        "stderr: {}",
        stderr(&output)
    );
}

#[test]
fn mount_refuses_a_mountpoint_that_is_not_empty() {
    let mountpoint = tempfile::tempdir().unwrap();
    std::fs::write(mountpoint.path().join("keep.txt"), b"mine").unwrap();
    let output = slashfs(&["mount", "Drive", mountpoint.path().to_str().unwrap()]);

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("not empty"),
        "stderr: {}",
        stderr(&output)
    );
}

#[test]
fn unmount_of_a_folder_with_no_drive_on_it_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let output = slashfs(&["unmount", dir.path().to_str().unwrap()]);

    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(
        stderr.contains("no slashfs Drive is mounted at"),
        "stderr: {stderr}"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn mount_on_linux_without_an_agent_token_says_to_set_one() {
    let mountpoint = tempfile::tempdir().unwrap();
    let output = slashfs(&["mount", "Drive", mountpoint.path().to_str().unwrap()]);

    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(
        stderr.contains("set SLASHFS_AGENT_TOKEN"),
        "stderr: {stderr}"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn the_linux_cli_offers_only_mount_status_and_unmount() {
    let output = slashfs(&["--help"]);

    let help = String::from_utf8_lossy(&output.stdout);
    let commands: Vec<&str> = help
        .lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert_eq!(commands, ["mount", "unmount", "status", "help"], "{help}");
}

#[test]
#[cfg(target_os = "linux")]
fn the_linux_cli_has_no_login() {
    let output = slashfs(&["login"]);

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("unrecognized subcommand"),
        "stderr: {}",
        stderr(&output)
    );
}
