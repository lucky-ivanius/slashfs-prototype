//! CLI tests for `slashfs login` (issue #37), running the built binary. The browser is
//! played by the test: it reads the sign-in URL and calls the loopback callback itself.
//! A fake `open` on `PATH` records whether the CLI tried to open a browser.
//!
//! Nothing here reaches the token exchange, so nothing writes to the Keychain. A sign-in
//! that succeeds is tested in-process with a fake session store, in `src/sign_in.rs`.

use std::io::{BufRead, BufReader, Read};
use std::net::TcpStream;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const CLERK_ISSUER: &str = "https://clerk.never-signed-in.invalid";

/// A running `slashfs login`.
struct Login {
    child: Child,
    stdout: BufReader<ChildStdout>,
    /// Holds the fake `open`, and the file it writes when it runs.
    fake_bin: tempfile::TempDir,
}

impl Login {
    /// Starts `slashfs <args>` with a fake `open` first on `PATH`.
    fn start(args: &[&str]) -> Self {
        let fake_bin = tempfile::tempdir().unwrap();
        let open = fake_bin.path().join("open");
        std::fs::write(
            &open,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
                fake_bin.path().join("opened").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let path = format!(
            "{}:{}",
            fake_bin.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_slashfs"))
            .args(args)
            .env("PATH", path)
            .env("SLASHFS_CLERK_ISSUER", CLERK_ISSUER)
            .env("SLASHFS_CLERK_CLIENT_ID", "slashfs-cli-test")
            .env("SLASHFS_RELAYER_URL", "http://127.0.0.1:9")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run slashfs");
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdout,
            fake_bin,
        }
    }

    /// The next line on stdout.
    fn next_line(&mut self) -> String {
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        line
    }

    /// The rest of stdout, once the CLI has exited, and how it exited.
    fn finish(mut self) -> (String, ExitStatus) {
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).unwrap();
        (rest, self.child.wait().unwrap())
    }

    /// What the fake `open` was asked to open, if it ran.
    fn opened(&self) -> Option<String> {
        std::fs::read_to_string(self.fake_bin.path().join("opened")).ok()
    }

    /// Sends `signal` to the CLI, as the App does to cancel it, then returns the rest of
    /// stdout and how it exited.
    fn finish_killed(self, signal: i32) -> (String, ExitStatus) {
        let pid = libc::pid_t::try_from(self.child.id()).unwrap();
        // SAFETY: `kill` only sends a signal. `pid` is our own child, which hasn't been
        // waited for, so its ID can't have been reused.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
        self.finish()
    }
}

/// The sign-in URL of an `open_url` event.
fn sign_in_url(line: &str) -> url::Url {
    let event: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(event["v"], 1, "{event}");
    assert_eq!(event["event"], "open_url", "{event}");
    let url = url::Url::parse(event["url"].as_str().unwrap()).unwrap();
    assert_eq!(
        url.as_str().split('?').next(),
        Some(format!("{CLERK_ISSUER}/oauth/authorize").as_str())
    );
    url
}

fn query_param(url: &url::Url, name: &str) -> String {
    url.query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| panic!("no {name} in {url}"))
}

/// The address the sign-in at `url` listens on for the browser.
fn callback_address(url: &url::Url) -> String {
    let redirect = url::Url::parse(&query_param(url, "redirect_uri")).unwrap();
    assert_eq!(redirect.host_str(), Some("127.0.0.1"), "{redirect}");
    assert_eq!(redirect.path(), "/callback", "{redirect}");
    format!("127.0.0.1:{}", redirect.port().unwrap())
}

/// `stream` with the sign-in URL in its first line replaced by `recording`'s: each sign-in
/// has its own port, PKCE challenge and state.
fn as_recorded(stream: &str, url: &url::Url, recording: &str) -> String {
    let recorded: serde_json::Value =
        serde_json::from_str(recording.lines().next().unwrap()).unwrap();
    stream.replacen(
        &serde_json::to_string(url.as_str()).unwrap(),
        &recorded["url"].to_string(),
        1,
    )
}

/// Comes back from the browser to the sign-in at `url`, with `query` and the sign-in's
/// state.
fn come_back(url: &url::Url, query: &str) {
    let callback = format!(
        "{}?{query}&state={}",
        query_param(url, "redirect_uri"),
        query_param(url, "state")
    );
    let page = reqwest::blocking::get(callback).unwrap();
    assert!(page.status().is_success(), "{}", page.status());
}

#[test]
fn login_with_json_for_an_account_that_is_not_invited_ends_with_its_own_error() {
    let recording = include_str!("../../../fixtures/cli-json/login-not-invited.jsonl");
    let mut login = Login::start(&["--json", "login"]);
    let first = login.next_line();
    let url = sign_in_url(&first);

    // What Clerk's restricted sign-up mode says when someone without an invite signs up.
    come_back(
        &url,
        "error=sign_up_mode_restricted&error_description=New+sign-ups+are+currently+restricted.",
    );

    let opened = login.opened();
    let (rest, status) = login.finish();
    assert_eq!(status.code(), Some(1));
    assert_eq!(as_recorded(&(first + &rest), &url, recording), recording);
    assert_eq!(opened, None, "slashfs opened a browser itself");
}

#[test]
fn a_killed_login_with_json_leaves_nothing_listening() {
    let recording = include_str!("../../../fixtures/cli-json/login-cancelled.jsonl");
    let mut login = Login::start(&["--json", "login"]);
    let first = login.next_line();
    let url = sign_in_url(&first);
    let callback = callback_address(&url);
    assert!(TcpStream::connect(&callback).is_ok(), "nothing listened");

    let opened = login.opened();
    let (rest, status) = login.finish_killed(libc::SIGTERM);

    assert!(!status.success());
    assert_eq!(as_recorded(&(first + &rest), &url, recording), recording);
    let err = TcpStream::connect(&callback).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::ConnectionRefused, "{err}");
    assert_eq!(opened, None, "slashfs opened a browser itself");
}

#[test]
fn login_without_json_still_opens_the_browser_and_writes_nothing_to_stdout() {
    let mut login = Login::start(&["login"]);
    let give_up = Instant::now() + Duration::from_secs(30);
    let opened = loop {
        if let Some(opened) = login.opened() {
            break opened;
        }
        assert!(Instant::now() < give_up, "the browser was never opened");
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = login.child.stderr.take().unwrap();

    let (stdout, _) = login.finish_killed(libc::SIGTERM);

    let url = url::Url::parse(opened.trim()).unwrap();
    assert_eq!(query_param(&url, "client_id"), "slashfs-cli-test");
    let mut said = String::new();
    stderr.read_to_string(&mut said).unwrap();
    assert!(said.contains("opening your browser to sign in"), "{said}");
    assert!(said.contains(url.as_str()), "{said}");
    assert_eq!(stdout, "");
}
