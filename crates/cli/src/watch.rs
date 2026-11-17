//! `slashfs status --watch` (issue #39): `status` that keeps running, and says again what
//! the mounted Drives report each time any of it changes.
//!
//! It learns about changes as `status` does: it asks every mount on its status socket, every
//! [`POLL`], and compares the answers with the last ones it sent. It sends a report at
//! once, then one for each change: Pending bytes, a Commit starting, landing or failing,
//! a Drive turning read-only or blocked, a Drive mounted or unmounted. It sends nothing
//! while nothing changes. The status socket stays private between CLI processes.
//!
//! It runs until it is killed, or its caller goes away: it stops once a report can't be
//! written, or its parent process has exited, so a watch an App started never outlives it.

use std::io::Write;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use slashfs_nfs::mount::Mounted;

use crate::json::{self, Events};
use crate::mount_cmd;
use crate::status::Report;

/// How often the watch asks the mounts for their status.
const POLL: Duration = Duration::from_secs(1);

/// Every mounted Drive at one moment, with the report its server sent, or `None` if it did
/// not answer.
pub type Snapshot = Vec<(Mounted, Option<Report>)>;

/// `slashfs status --watch`: what `status` shows, again each time it changes.
///
/// # Errors
///
/// Returns an error if the mount table cannot be read.
pub fn status_watch() -> Result<()> {
    let mut out = std::io::stdout();
    let mut first = true;
    watch(
        mount_cmd::mounted_drives,
        |snapshot| {
            let separator = if std::mem::take(&mut first) { "" } else { "\n" };
            let shown = mount_cmd::describe_mounted(snapshot, SystemTime::now());
            write!(out, "{separator}{shown}")
                .and_then(|()| out.flush())
                .is_ok()
        },
        POLL,
        parent_is_alive(),
    )
}

/// [`status_watch`] under `--json`: a `status` event at once, and another each time what
/// it reports changes. It sends no `result`: it ends when it is killed.
///
/// # Errors
///
/// As [`status_watch`]. The caller ends the stream with an `error` event then.
pub fn status_watch_json(events: &mut Events<impl Write>) -> Result<()> {
    watch(
        mount_cmd::mounted_drives,
        |snapshot| events.status(&json::StatusResult::of(snapshot)).is_ok(),
        POLL,
        parent_is_alive(),
    )
}

/// Sends what `read` says now with `send`, then again each time it changes, reading every
/// `poll`, for as long as `keep_going` says to after each read. `send` says whether the
/// report reached anyone; once it hasn't, the watch stops.
fn watch(
    mut read: impl FnMut() -> Result<Snapshot>,
    mut send: impl FnMut(&Snapshot) -> bool,
    poll: Duration,
    mut keep_going: impl FnMut() -> bool,
) -> Result<()> {
    let mut sent: Option<Snapshot> = None;
    loop {
        let now = read()?;
        if sent.as_ref() != Some(&now) {
            if !send(&now) {
                return Ok(());
            }
            sent = Some(now);
        }
        if !keep_going() {
            return Ok(());
        }
        std::thread::sleep(poll);
    }
}

/// Whether the process that started this one is still running. Once it has exited, this
/// process has a new parent: launchd, which no caller of a watch is. A watch whose caller
/// exited before it started has launchd as its parent from the start.
fn parent_is_alive() -> impl FnMut() -> bool {
    /// launchd's process ID.
    const LAUNCHD: libc::pid_t = 1;
    // SAFETY: getppid has no preconditions and cannot fail.
    let parent = unsafe { libc::getppid() };
    move || {
        // SAFETY: as above.
        let now = unsafe { libc::getppid() };
        now == parent && now != LAUNCHD
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    use super::*;
    use crate::status::LastCommit;

    /// `name`'s mount at `/Users/me/slashfs/<name>`.
    fn mounted(name: &str) -> Mounted {
        Mounted {
            source: "localhost:/slashfs-11111111".to_string(),
            mountpoint: PathBuf::from("/Users/me/slashfs").join(name),
        }
    }

    /// A report from Drive `name` with nothing Pending and no Commit yet.
    fn report(name: &str) -> Report {
        Report {
            drive: name.to_string(),
            read_only: false,
            pending_bytes: 0,
            pending: false,
            committing: false,
            blocked: false,
            last_commit: None,
            last_error: None,
        }
    }

    /// The `--json` stream a watch writes while the mounts report `snapshots`, one per poll,
    /// and then stops.
    fn stream(snapshots: Vec<Snapshot>) -> String {
        let left = RefCell::new(VecDeque::from(snapshots));
        let mut out = Vec::new();
        let mut events = Events::new(&mut out);

        watch(
            || Ok(left.borrow_mut().pop_front().expect("a snapshot")),
            |snapshot| events.status(&json::StatusResult::of(snapshot)).is_ok(),
            Duration::ZERO,
            || !left.borrow().is_empty(),
        )
        .unwrap();

        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_commit_running_then_landing_sends_a_report_per_change_as_recorded() {
        let pending = Report {
            pending_bytes: 1_572_864,
            pending: true,
            ..report("Photos")
        };
        let committing = Report {
            committing: true,
            ..pending.clone()
        };
        let landed = Report {
            last_commit: Some(LastCommit {
                at_unix_secs: 1_763_380_000,
                took_ms: 4_200,
                packs: 1,
                pack_bytes: 262_144,
            }),
            ..report("Photos")
        };
        let photos = |r: &Report| vec![(mounted("Photos"), Some(r.clone()))];

        let out = stream(vec![
            photos(&pending),
            photos(&pending),
            photos(&committing),
            photos(&committing),
            photos(&landed),
            photos(&landed),
        ]);

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/status-watch-commit.jsonl")
        );
    }

    #[test]
    fn a_drive_whose_writer_lease_is_taken_over_turns_blocked_as_recorded() {
        let committing = Report {
            pending_bytes: 4096,
            pending: true,
            committing: true,
            ..report("Work")
        };
        let blocked = Report {
            read_only: true,
            committing: false,
            blocked: true,
            last_error: Some(slashfs_core::Error::LeaseLost.to_string()),
            ..committing.clone()
        };
        let work = |r: &Report| vec![(mounted("Work"), Some(r.clone()))];

        let out = stream(vec![work(&committing), work(&blocked)]);

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/status-watch-blocked.jsonl")
        );
    }

    #[test]
    fn a_drive_mounted_or_unmounted_is_a_change_and_nothing_mounted_is_reported_at_once() {
        let out = stream(vec![
            vec![],
            vec![(mounted("Photos"), Some(report("Photos")))],
            vec![(mounted("Photos"), None)],
            vec![],
        ]);

        let events: Vec<serde_json::Value> = out
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let counts: Vec<usize> = events
            .iter()
            .map(|e| e["drives"].as_array().unwrap().len())
            .collect();
        assert_eq!(counts, [0, 1, 1, 0]);
        assert!(events.iter().all(|e| e["event"] == "status"), "{out}");
    }

    #[test]
    fn the_watch_stops_once_nobody_reads_its_reports() {
        let mut reads = 0;
        let mut sends = 0;

        watch(
            || {
                reads += 1;
                Ok(vec![(
                    mounted("Photos"),
                    Some(Report {
                        pending_bytes: reads,
                        ..report("Photos")
                    }),
                )])
            },
            |_| {
                sends += 1;
                false
            },
            Duration::ZERO,
            || true,
        )
        .unwrap();

        assert_eq!((reads, sends), (1, 1));
    }

    #[test]
    fn a_mount_table_that_cannot_be_read_ends_the_watch_with_its_error() {
        let err = watch(
            || Err(anyhow::anyhow!("reading the mount table: denied")),
            |_| true,
            Duration::ZERO,
            || true,
        )
        .unwrap_err();

        assert!(err.to_string().contains("mount table"), "{err}");
    }
}
