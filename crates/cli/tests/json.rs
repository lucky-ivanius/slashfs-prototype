//! CLI tests for `--json` (ADR-0013): what the built binary writes to stdout, compared with
//! the recorded event streams in `fixtures/cli-json/`. The macOS App's tests replay the
//! same recordings, so a change here is a change to the App's contract.

use std::process::{Command, Output};

/// Runs `slashfs` signed in to nothing, so no command can reach a Relayer.
fn slashfs(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(args)
        .env(
            "SLASHFS_CLERK_ISSUER",
            "https://clerk.never-signed-in.invalid",
        )
        .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
        .env("SLASHFS_RELAYER_URL", "http://127.0.0.1:9")
        .output()
        .expect("run slashfs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

/// Whether a slashfs Drive is mounted on this Mac, as one may be on a developer's. CI's
/// runners have none.
fn a_drive_is_mounted() -> bool {
    !slashfs_nfs::mount::slashfs_mounts()
        .expect("read the mount table")
        .is_empty()
}

/// Checks that `out` is newline-delimited JSON, every event `"v": 1` with a name, and
/// that the last event, and only the last, is a `result` or an `error`. Returns the last.
fn check_stream(out: &str) -> serde_json::Value {
    assert!(out.ends_with('\n'), "stdout does not end a line: {out:?}");
    let events: Vec<serde_json::Value> = out
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line:?}")))
        .collect();
    let (last, before) = events.split_last().expect("at least one event");
    for event in &events {
        assert_eq!(event["v"], 1, "{event}");
        assert!(event["event"].is_string(), "{event}");
    }
    for event in before {
        assert!(
            !matches!(event["event"].as_str(), Some("result" | "error")),
            "a final event before the last: {event}"
        );
    }
    assert!(
        matches!(last["event"].as_str(), Some("result" | "error")),
        "{last}"
    );
    last.clone()
}

#[test]
fn status_with_nothing_mounted_matches_the_recording() {
    for args in [&["--json", "status"][..], &["status", "--json"]] {
        let output = slashfs(args);

        assert!(output.status.success(), "{args:?}: {}", output.status);
        let out = stdout(&output);
        let result = check_stream(&out);
        if a_drive_is_mounted() {
            // The recording is of a Mac with nothing mounted; this one has a Drive.
            assert!(result["drives"].is_array(), "{result}");
            continue;
        }
        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/status-empty.jsonl"),
            "{args:?}"
        );
    }
}

#[test]
fn session_on_a_mac_that_never_signed_in_matches_the_recording() {
    let output = slashfs(&["--json", "--network", "galileo", "session"]);

    assert!(output.status.success(), "{}", output.status);
    assert_eq!(
        stdout(&output),
        include_str!("../../../fixtures/cli-json/session-signed-out.jsonl")
    );
}

#[test]
fn session_without_json_says_to_log_in_and_fails() {
    let output = slashfs(&["session"]);

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("not signed in for 0G Galileo"), "{stderr}");
    assert!(stderr.contains("slashfs login"), "{stderr}");
}

#[test]
fn status_takes_the_network_like_every_command() {
    let output = slashfs(&["--json", "--network", "mainnet", "status"]);

    assert!(output.status.success(), "{}", output.status);
    check_stream(&stdout(&output));
}

#[test]
fn a_command_with_no_json_output_yet_ends_with_one_error_event_and_fails() {
    let output = slashfs(&["--json", "--network", "galileo", "cat", "Drive", "a.txt"]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout(&output),
        include_str!("../../../fixtures/cli-json/error-json-unsupported.jsonl")
    );
}

#[test]
fn a_command_line_that_does_not_parse_ends_with_a_usage_error_event() {
    let output = slashfs(&["--json", "status", "--no-such-flag"]);

    assert_eq!(output.status.code(), Some(2));
    let error = check_stream(&stdout(&output));
    assert_eq!(error["event"], "error");
    assert_eq!(error["code"], "usage");
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains("--no-such-flag"), "{message}");
}

#[test]
fn status_without_json_is_still_for_people() {
    if a_drive_is_mounted() {
        // The output names this Mac's Drives; the check below is of a Mac with none.
        return;
    }

    let output = slashfs(&["status"]);

    assert!(output.status.success(), "{}", output.status);
    assert_eq!(stdout(&output), "No slashfs Drive is mounted.\n");
}
