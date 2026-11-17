//! The `--json` output: the contract between the CLI and the Apps (ADR-0013).
//!
//! Under `--json`, stdout carries only newline-delimited JSON events, one per line. Every
//! event has `"v"`, the contract's major version, and `"event"`, its name. A command ends
//! with exactly one `result`, carrying the command's own fields, or one `error`, carrying
//! an [`ErrorCode`] and a message for people. Anything else a command says goes to stderr.
//!
//! The recorded event streams in `fixtures/cli-json/` are the contract's examples. The CLI's
//! tests compare its output with them, and the macOS App's tests replay them. Changing an
//! event's shape is a breaking change, and bumps [`VERSION`].

use std::borrow::Cow;
use std::io::Write;
use std::path::Path;

use serde::Serialize;

use crate::status::{self, Report};

/// The contract's major version, sent as every event's `"v"`.
pub const VERSION: u32 = 1;

/// Why a command failed, as callers tell failures apart. Every code the CLI sends is here,
/// and each is part of the contract: a code is never renamed or reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The command line could not be parsed.
    Usage,
    /// The command has no `--json` output yet.
    JsonUnsupported,
    /// `login` gave up: nobody finished signing in in the browser in time.
    SignInTimedOut,
    /// The account signing in is not on the invite list.
    NotInvited,
    /// Any failure with no code of its own. The message says what went wrong.
    Other,
}

impl ErrorCode {
    /// The code for `err`: the first [`CodedError`] in its chain, or [`ErrorCode::Other`].
    pub fn of(err: &anyhow::Error) -> Self {
        err.chain()
            .find_map(|cause| cause.downcast_ref::<CodedError>())
            .map_or(Self::Other, |coded| coded.code)
    }
}

/// An error that carries its [`ErrorCode`], for a failure callers need to tell apart.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct CodedError {
    code: ErrorCode,
    message: String,
}

impl CodedError {
    /// An error with `code`, and `message` for people.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// One line of output: the envelope every event shares, around the event's own fields.
#[derive(Serialize)]
struct Event<'a, B> {
    v: u32,
    event: &'a str,
    #[serde(flatten)]
    body: B,
}

/// The line for the event called `event`, with `body`'s fields, ending in a newline.
fn render(event: &str, body: impl Serialize) -> Vec<u8> {
    let event = Event {
        v: VERSION,
        event,
        body,
    };
    // These types are structs of strings, numbers, bools and options, which always
    // serialize.
    let mut line = serde_json::to_vec(&event).expect("an event serializes to JSON");
    line.push(b'\n');
    line
}

/// Where a command's events go: stdout in a real run, a buffer in tests.
pub struct Events<W: Write> {
    out: W,
}

impl Events<std::io::Stdout> {
    /// Events on stdout, for the caller that ran the CLI.
    pub fn stdout() -> Self {
        Self::new(std::io::stdout())
    }
}

impl<W: Write> Events<W> {
    /// Events written to `out`.
    pub fn new(out: W) -> Self {
        Self { out }
    }

    /// Writes the event called `event`, with `body`'s fields, as one line.
    ///
    /// A failed write is ignored: in a real run the writer is the caller's pipe, and if the
    /// caller has gone there is nobody left to tell.
    fn send(&mut self, event: &str, body: impl Serialize) {
        let line = render(event, body);
        let _ = self.out.write_all(&line).and_then(|()| self.out.flush());
    }

    /// Asks the caller to open `url` in the user's browser, as `login` does with its
    /// sign-in page.
    pub fn open_url(&mut self, url: &str) {
        #[derive(Serialize)]
        struct Body<'a> {
            url: &'a str,
        }
        self.send("open_url", Body { url });
    }

    /// Ends a command with a `result` event carrying `body`'s fields.
    pub fn result(&mut self, body: impl Serialize) {
        self.send("result", body);
    }

    /// Ends a command with an `error` event.
    pub fn error(&mut self, code: ErrorCode, message: &str) {
        #[derive(Serialize)]
        struct Body<'a> {
            code: ErrorCode,
            message: &'a str,
        }
        self.send("error", Body { code, message });
    }

    /// Ends a command that failed with `err`: an `error` event with its code and its
    /// whole chain as the message.
    pub fn failed(&mut self, err: &anyhow::Error) {
        self.error(ErrorCode::of(err), &format!("{err:#}"));
    }
}

/// `login`'s result, once the session is in the Keychain. It has no fields of its own.
#[derive(Debug, Serialize)]
pub struct LoginResult {}

/// `session`'s result.
#[derive(Debug, Serialize)]
pub struct SessionResult {
    /// Whether this Mac has a sign-in session for the network that is fresh or can be
    /// refreshed.
    pub signed_in: bool,
}

/// `status`'s result: every mounted slashfs Drive, empty when none is.
#[derive(Debug, Serialize)]
pub struct StatusResult<'a> {
    /// The mounted Drives, in the mount table's order.
    pub drives: Vec<MountedDrive<'a>>,
}

/// A mounted Drive in `status`'s result.
#[derive(Debug, Serialize)]
pub struct MountedDrive<'a> {
    /// Where it is mounted. A path that isn't UTF-8 is shown with replacement characters, as
    /// JSON strings must be UTF-8.
    mountpoint: Cow<'a, str>,
    /// Whether its server answered. If it did not, nothing else is known about it.
    answering: bool,
    /// What its server said, when it answered.
    #[serde(flatten)]
    status: Option<DriveStatus<'a>>,
}

impl<'a> MountedDrive<'a> {
    /// The Drive at `mountpoint`, with the report its server sent, or `None` if it did not
    /// answer.
    pub fn new(mountpoint: &'a Path, report: Option<&'a Report>) -> Self {
        Self {
            mountpoint: mountpoint.to_string_lossy(),
            answering: report.is_some(),
            status: report.map(DriveStatus::from),
        }
    }
}

/// What a mounted Drive's server says about it. The same facts as the status socket's
/// [`Report`], which stays private between CLI processes.
#[derive(Debug, Serialize)]
struct DriveStatus<'a> {
    drive: &'a str,
    read_only: bool,
    pending_bytes: u64,
    pending: bool,
    committing: bool,
    blocked: bool,
    last_commit: Option<LastCommit>,
    last_error: Option<&'a str>,
}

/// The latest Commit that landed.
#[derive(Debug, Serialize)]
struct LastCommit {
    at_unix_secs: u64,
    took_ms: u64,
    packs: usize,
    pack_bytes: u64,
}

impl<'a> From<&'a Report> for DriveStatus<'a> {
    fn from(report: &'a Report) -> Self {
        Self {
            drive: &report.drive,
            read_only: report.read_only,
            pending_bytes: report.pending_bytes,
            pending: report.pending,
            committing: report.committing,
            blocked: report.blocked,
            last_commit: report.last_commit.as_ref().map(LastCommit::from),
            last_error: report.last_error.as_deref(),
        }
    }
}

impl From<&status::LastCommit> for LastCommit {
    fn from(c: &status::LastCommit) -> Self {
        Self {
            at_unix_secs: c.at_unix_secs,
            took_ms: c.took_ms,
            packs: c.packs,
            pack_bytes: c.pack_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn a_status_result_with_drives_matches_the_recording() {
        let photos = Report {
            drive: "Photos".to_string(),
            read_only: false,
            pending_bytes: 1_572_864,
            pending: true,
            committing: true,
            blocked: false,
            last_commit: Some(status::LastCommit {
                at_unix_secs: 1_763_380_000,
                took_ms: 4_200,
                packs: 1,
                pack_bytes: 262_144,
            }),
            last_error: None,
        };
        let work = Report {
            drive: "Work".to_string(),
            read_only: true,
            pending_bytes: 0,
            pending: false,
            committing: false,
            blocked: false,
            last_commit: None,
            last_error: None,
        };
        let mountpoints =
            ["Photos", "Work", "Old"].map(|name| PathBuf::from("/Users/me/slashfs").join(name));

        let result = StatusResult {
            drives: vec![
                MountedDrive::new(&mountpoints[0], Some(&photos)),
                MountedDrive::new(&mountpoints[1], Some(&work)),
                MountedDrive::new(&mountpoints[2], None),
            ],
        };

        assert_eq!(
            String::from_utf8(render("result", result)).unwrap(),
            include_str!("../../../fixtures/cli-json/status-drives.jsonl")
        );
    }

    #[test]
    fn an_error_takes_the_code_of_the_first_coded_error_in_its_chain() {
        let coded = anyhow::Error::new(CodedError::new(ErrorCode::Usage, "bad"))
            .context("while doing something");

        assert_eq!(ErrorCode::of(&coded), ErrorCode::Usage);
        assert_eq!(ErrorCode::of(&anyhow::anyhow!("plain")), ErrorCode::Other);
    }
}
