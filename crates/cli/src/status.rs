//! How `slashfs status` words a mount's [`DriveStatus`] (SPEC §5.5), and the byte and
//! duration formats every message uses.

use std::path::Path;
use std::time::{Duration, SystemTime};

use slashfs_client::mount::DriveStatus;

/// `status` as `slashfs status` shows it, under a heading naming the mountpoint.
pub fn describe(status: &DriveStatus, mountpoint: &Path, now: SystemTime) -> String {
    let read_only = if status.read_only { " (read-only)" } else { "" };
    let mut out = format!(
        "Drive {:?} at {}{read_only}\n",
        status.drive,
        mountpoint.display()
    );
    let pending = match (status.pending, status.pending_bytes) {
        (false, _) => "nothing".to_string(),
        (true, 0) => "no file content, only names or sizes".to_string(),
        (true, n) => human_bytes(n),
    };
    let running = if status.committing {
        " (a Commit is running)"
    } else {
        ""
    };
    out.push_str(&format!("  Pending:     {pending}{running}\n"));
    let last = match &status.last_commit {
        None => "none since this mount started".to_string(),
        Some(c) => {
            let ago = now.duration_since(c.at).unwrap_or_default();
            let packs = if c.packs == 1 { "Pack" } else { "Packs" };
            format!(
                "{} ago, {} {packs}, {}",
                human_duration(ago),
                c.packs,
                human_bytes(c.pack_bytes)
            )
        }
    };
    out.push_str(&format!("  Last Commit: {last}\n"));
    if let Some(error) = &status.last_error {
        out.push_str(&format!("  Last try failed, trying again: {error}\n"));
    }
    out
}

/// `n` bytes, rounded for people.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} bytes");
    }
    #[allow(
        clippy::cast_precision_loss,
        reason = "one decimal is all that is shown"
    )]
    let mut value = n as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// `d`, rounded for people.
pub fn human_duration(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        3600..86_400 => format!("{} h", secs / 3600),
        _ => format!("{} days", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use slashfs_client::mount::{LastCommit, MountState};

    use super::*;

    fn status() -> DriveStatus {
        DriveStatus {
            drive: "Drive".to_string(),
            state: MountState::Mounted,
            read_only: false,
            removed: false,
            pending_bytes: 3 * 1024 * 1024 / 2,
            pending: true,
            committing: true,
            last_commit: Some(LastCommit {
                at: UNIX_EPOCH + Duration::from_secs(1_000),
                took: Duration::from_millis(4_200),
                packs: 1,
                pack_bytes: 256 * 1024,
            }),
            last_error: None,
        }
    }

    #[test]
    fn status_shows_pending_bytes_and_when_the_last_commit_happened() {
        let now = UNIX_EPOCH + Duration::from_secs(1_004);

        let shown = describe(&status(), Path::new("/Users/me/slashfs/Drive"), now);

        assert_eq!(
            shown,
            "Drive \"Drive\" at /Users/me/slashfs/Drive\n  \
             Pending:     1.5 MiB (a Commit is running)\n  \
             Last Commit: 4 s ago, 1 Pack, 256.0 KiB\n"
        );
    }

    #[test]
    fn status_says_when_nothing_is_pending_and_why_commits_fail() {
        let mut s = status();
        s.pending = false;
        s.pending_bytes = 0;
        s.committing = false;
        s.last_commit = None;
        s.last_error = Some("storage error: offline".to_string());

        let shown = describe(&s, Path::new("/m"), SystemTime::now());

        assert!(shown.contains("Pending:     nothing\n"), "{shown}");
        assert!(shown.contains("none since this mount started"), "{shown}");
        assert!(
            shown.contains("trying again: storage error: offline"),
            "{shown}"
        );
    }

    #[test]
    fn status_says_when_an_agents_drive_is_read_only() {
        let mut s = status();
        s.read_only = true;

        let shown = describe(&s, Path::new("/m"), SystemTime::now());

        assert!(
            shown.starts_with("Drive \"Drive\" at /m (read-only)\n"),
            "{shown}"
        );
    }
}
