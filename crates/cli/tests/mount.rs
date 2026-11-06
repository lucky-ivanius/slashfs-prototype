//! CLI tests for `slashfs mount` and `slashfs unmount` (issue #6). None of them mounts
//! anything: a test that touched a mount would set off macOS's network-volume prompt
//! (ADR-0001). They cover the checks that fail before any server starts.

use std::process::Command;

fn slashfs(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(args)
        .output()
        .expect("run slashfs")
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn mount_rejects_a_malformed_head_before_connecting() {
    let output = slashfs(&["mount", "not-a-head"]);

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("Head"),
        "stderr: {}",
        stderr(&output)
    );
}

#[test]
fn mount_from_the_in_memory_store_explains_why_it_cannot_work() {
    let head = "00".repeat(88);
    let mountpoint = tempfile::tempdir().unwrap();
    let output = slashfs(&[
        "mount",
        &head,
        mountpoint.path().to_str().unwrap(),
        "--network",
        "memory",
    ]);

    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("does not outlive"),
        "stderr: {}",
        stderr(&output)
    );
}

#[test]
fn mount_refuses_a_mountpoint_that_is_not_empty() {
    let head = "00".repeat(88);
    let mountpoint = tempfile::tempdir().unwrap();
    std::fs::write(mountpoint.path().join("keep.txt"), b"mine").unwrap();
    let output = slashfs(&["mount", &head, mountpoint.path().to_str().unwrap()]);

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
