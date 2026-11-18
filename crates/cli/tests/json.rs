//! CLI tests for `--json` (ADR-0013): what the built binary writes to stdout, compared with
//! the recorded event streams in `fixtures/cli-json/`. The macOS App's tests replay the
//! same recordings, so a change here is a change to the App's contract.

use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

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
fn drive_list_on_a_mac_that_never_signed_in_ends_with_not_signed_in() {
    let output = slashfs(&["--json", "--network", "galileo", "drive", "list"]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout(&output),
        include_str!("../../../fixtures/cli-json/drive-list-not-signed-in.jsonl")
    );
}

#[test]
fn init_with_a_name_that_cannot_be_a_drive_name_ends_with_invalid_drive_name() {
    // The name is checked before signing in, so this needs no session.
    let output = slashfs(&["--json", "--network", "galileo", "init", "Photos/2026"]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout(&output),
        include_str!("../../../fixtures/cli-json/init-invalid-name.jsonl")
    );
}

#[test]
fn init_on_a_mac_that_never_signed_in_ends_with_not_signed_in() {
    let output = slashfs(&["--json", "--network", "galileo", "init", "Photos"]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stdout(&output),
        include_str!("../../../fixtures/cli-json/init-not-signed-in.jsonl")
    );
}

#[test]
fn recover_on_a_mac_that_never_signed_in_ends_with_not_signed_in_and_repeats_no_phrase() {
    use std::io::Write;

    let phrase = "foam ketchup cattle exist effort ugly excess truth actual slow midnight \
                  notice achieve survey castle fault all stock steak fit trigger arm repair \
                  bracket";
    let mut child = Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(["--json", "--network", "galileo", "recover"])
        .env(
            "SLASHFS_CLERK_ISSUER",
            "https://clerk.never-signed-in.invalid",
        )
        .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
        .env("SLASHFS_RELAYER_URL", "http://127.0.0.1:9")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run slashfs");
    // The pipe holds the phrase whether or not the CLI reads it, as when the App writes it.
    child
        .stdin
        .take()
        .unwrap()
        .write_all(phrase.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();

    assert_eq!(output.status.code(), Some(1));
    let out = stdout(&output);
    assert_eq!(
        out,
        include_str!("../../../fixtures/cli-json/recover-not-signed-in.jsonl")
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    for word in ["ketchup", "midnight", "bracket"] {
        assert!(!out.contains(word) && !stderr.contains(word), "{word:?}");
    }
}

#[test]
fn status_watch_sends_a_report_at_once_and_ends_quietly_when_killed() {
    use std::io::{BufRead, BufReader, Read};

    let mut child = Command::new(env!("CARGO_BIN_EXE_slashfs"))
        .args(["--json", "status", "--watch"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run slashfs");
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();

    let pid = libc::pid_t::try_from(child.id()).unwrap();
    // SAFETY: `kill` only sends a signal. `pid` is our own child, which hasn't been waited
    // for, so its ID can't have been reused.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).unwrap();
    let status = child.wait().unwrap();

    let event: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(event["v"], 1, "{event}");
    assert_eq!(event["event"], "status", "{event}");
    assert!(event["drives"].is_array(), "{event}");
    if !a_drive_is_mounted() {
        assert_eq!(first, "{\"v\":1,\"event\":\"status\",\"drives\":[]}\n");
    }
    // Only whole `status` events, and no final event: a watch ends when it is killed.
    for line in rest.lines() {
        let event: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(event["event"], "status", "{event}");
    }
    assert_eq!(status.signal(), Some(libc::SIGTERM), "{status}");
}

#[test]
fn status_watch_stops_by_itself_once_the_program_that_started_it_has_gone() {
    // The shell starts the watch in the background and exits at once, as an App that
    // crashes would.
    let output = Command::new("/bin/sh")
        .args([
            "-c",
            r#""$0" --json status --watch > /dev/null 2>&1 & echo $!"#,
            env!("CARGO_BIN_EXE_slashfs"),
        ])
        .output()
        .expect("run sh");
    let pid: libc::pid_t = String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let give_up = Instant::now() + Duration::from_secs(10);
    // SAFETY: signal 0 only checks that the process exists. Its ID could only be reused
    // after it has exited, which is what the loop waits for.
    while unsafe { libc::kill(pid, 0) } == 0 {
        assert!(Instant::now() < give_up, "the watch kept running");
        std::thread::sleep(Duration::from_millis(50));
    }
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
