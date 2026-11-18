//! The `--json` output: the contract between the CLI and the Apps (ADR-0013).
//!
//! Under `--json`, stdout carries only newline-delimited JSON events, one per line. Every
//! event has `"v"`, the contract's major version, and `"event"`, its name. A command ends
//! with exactly one `result`, carrying the command's own fields, or one `error`, carrying
//! an [`ErrorCode`] and a message for people. Anything else a command says goes to stderr.
//!
//! The recorded event streams in `fixtures/cli-json/` are the contract's examples. The CLI's
//! tests compare its output with them, and the macOS App's tests replay them. Changing an
//! event's shape is a breaking change, and bumps [`VERSION`]: removing or renaming a field,
//! or changing what one means. A new event, a new error code, or a new field that readers can
//! leave out, such as an `error`'s `word`, is not, so readers ignore what they don't know.

use std::borrow::Cow;
use std::io::Write;
use std::path::Path;

use serde::Serialize;
use slashfs_core::error::PhraseProblem;
use slashfs_core::relayer::RelayerError;
use slashfs_nfs::mount::Mounted;

use crate::status::{self, Report};
use crate::{agent, drive_cmd};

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
    /// This Mac has no sign-in session for the network, or it expired or was refused. The
    /// user signs in with `login`.
    NotSignedIn,
    /// The account has Drives, but this Mac has no Master Key that opens them. The user
    /// enters their Recovery Phrase with `recover`.
    NoMasterKey,
    /// `init` was given a name that can't be a Drive's name. The message says why.
    InvalidDriveName,
    /// `init` was given the name of a Drive the user already has.
    DriveNameTaken,
    /// `recover` was given text that is not 24 Recovery Phrase words, or whose words don't
    /// fit together. When one word is not a Recovery Phrase word, the event's `word` field
    /// gives its place, counting from 1.
    InvalidRecoveryPhrase,
    /// `recover` was given a valid Recovery Phrase that opens none of the account's Drives.
    WrongRecoveryPhrase,
    /// `recover` found that the account has no Drives yet, so there is nothing to recover.
    /// The user sets slashfs up with `init` instead.
    NothingToRecover,
    /// Any failure with no code of its own. The message says what went wrong.
    Other,
}

impl ErrorCode {
    /// The code for `err`: the first [`CodedError`] in its chain, or
    /// [`ErrorCode::NotSignedIn`] for a sign-in the Relayer refused, or
    /// [`ErrorCode::InvalidRecoveryPhrase`] for text that is not a Recovery Phrase, or
    /// [`ErrorCode::Other`].
    pub fn of(err: &anyhow::Error) -> Self {
        err.chain()
            .find_map(|cause| {
                if let Some(coded) = cause.downcast_ref::<CodedError>() {
                    return Some(coded.code);
                }
                if let Some(slashfs_core::Error::RecoveryPhrase(_)) = cause.downcast_ref() {
                    return Some(Self::InvalidRecoveryPhrase);
                }
                match cause.downcast_ref::<RelayerError>() {
                    Some(RelayerError::NotSignedIn(_)) => Some(Self::NotSignedIn),
                    _ => None,
                }
            })
            .unwrap_or(Self::Other)
    }
}

/// The place, counting from 1, of the word in a Recovery Phrase that `err` says is not a
/// Recovery Phrase word, if it says so.
fn refused_word(err: &anyhow::Error) -> Option<usize> {
    err.chain().find_map(|cause| match cause.downcast_ref() {
        Some(slashfs_core::Error::RecoveryPhrase(PhraseProblem::UnknownWord(word))) => Some(*word),
        _ => None,
    })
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
        let _ = self.try_send(event, body);
    }

    /// [`send`](Self::send), returning a failed write.
    fn try_send(&mut self, event: &str, body: impl Serialize) -> std::io::Result<()> {
        let line = render(event, body);
        self.out.write_all(&line).and_then(|()| self.out.flush())
    }

    /// Sends one report of `status --watch`, a `status` event with the fields of `status`'s
    /// result.
    ///
    /// # Errors
    ///
    /// Returns the write's error, so a watch whose caller has gone can stop.
    pub fn status(&mut self, report: &StatusResult<'_>) -> std::io::Result<()> {
        self.try_send("status", report)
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

    /// Hands the caller the Recovery Phrase of a Master Key `init` has just made, as its
    /// 24 words in order, for the caller to show the user once. This is the only event
    /// that ever carries the phrase.
    pub fn recovery_phrase(&mut self, phrase: &str) {
        #[derive(Serialize)]
        struct Body<'a> {
            words: Vec<&'a str>,
        }
        self.send(
            "recovery_phrase",
            Body {
                words: phrase.split_whitespace().collect(),
            },
        );
    }

    /// Ends a command with a `result` event carrying `body`'s fields.
    pub fn result(&mut self, body: impl Serialize) {
        self.send("result", body);
    }

    /// Ends a command with an `error` event.
    pub fn error(&mut self, code: ErrorCode, message: &str) {
        self.error_at_word(code, message, None);
    }

    /// Ends a command with an `error` event, with the place of the refused Recovery Phrase
    /// word, if there is one, as its `word` field.
    fn error_at_word(&mut self, code: ErrorCode, message: &str, word: Option<usize>) {
        #[derive(Serialize)]
        struct Body<'a> {
            code: ErrorCode,
            message: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            word: Option<usize>,
        }
        self.send(
            "error",
            Body {
                code,
                message,
                word,
            },
        );
    }

    /// Ends a command that failed with `err`: an `error` event with its code and its
    /// whole chain as the message.
    pub fn failed(&mut self, err: &anyhow::Error) {
        self.error_at_word(ErrorCode::of(err), &format!("{err:#}"), refused_word(err));
    }
}

/// `login`'s result, once the session is in the Keychain. It has no fields of its own.
#[derive(Debug, Serialize)]
pub struct LoginResult {}

/// `init`'s result, once the Drive is made.
#[derive(Debug, Serialize)]
pub struct InitResult<'a> {
    /// The new Drive's name.
    pub name: &'a str,
}

/// `recover`'s result, once the Master Key is in the Keychain. It has no fields of its own.
#[derive(Debug, Serialize)]
pub struct RecoverResult {}

/// `session`'s result.
#[derive(Debug, Serialize)]
pub struct SessionResult {
    /// Whether this Mac has a sign-in session for the network that is fresh or can be
    /// refreshed.
    pub signed_in: bool,
}

/// `drive list`'s result: every Drive the user owns on the network, empty when they have none.
#[derive(Debug, Serialize)]
pub struct DrivesResult<'a> {
    /// The Drives, by name.
    pub drives: Vec<ListedDrive<'a>>,
}

/// One of the user's Drives in `drive list`'s result.
#[derive(Debug, Serialize)]
pub struct ListedDrive<'a> {
    /// The Drive ID, in hex. It is not secret: every Pack's 0G tag carries it (SPEC §8).
    id: String,
    /// The Drive's name.
    name: &'a str,
    /// Where it is mounted on this Mac, or `None` if it isn't. A path that isn't UTF-8 is
    /// shown with replacement characters.
    mountpoint: Option<Cow<'a, str>>,
    /// Whether "Mount at login" is on: a launchd job mounts it at every login.
    mount_at_login: bool,
}

impl<'a> From<&'a drive_cmd::Listed> for ListedDrive<'a> {
    fn from(drive: &'a drive_cmd::Listed) -> Self {
        Self {
            id: agent::hex(&drive.id),
            name: &drive.name,
            mountpoint: drive.mountpoint.as_deref().map(Path::to_string_lossy),
            mount_at_login: drive.mount_at_login,
        }
    }
}

/// `status`'s result, and each report of `status --watch`: every mounted slashfs Drive,
/// empty when none is.
#[derive(Debug, Serialize)]
pub struct StatusResult<'a> {
    /// The mounted Drives, in the mount table's order.
    pub drives: Vec<MountedDrive<'a>>,
}

impl<'a> StatusResult<'a> {
    /// The result for `mounted`: each mount, with the report its server sent, or `None` if
    /// it did not answer.
    pub fn of(mounted: &'a [(Mounted, Option<Report>)]) -> Self {
        Self {
            drives: mounted
                .iter()
                .map(|(target, report)| MountedDrive::new(&target.mountpoint, report.as_ref()))
                .collect(),
        }
    }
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
