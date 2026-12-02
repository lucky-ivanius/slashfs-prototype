use std::path::Path;
use std::time::{Duration, SystemTime};

use slashfs_client::mount::{DriveStatus, LastCommit};

pub fn describe(status: &DriveStatus, mountpoint: &Path, now: SystemTime) -> String {
    let read_only = if status.read_only { " (read-only)" } else { "" };
    let mut out = format!(
        "Drive {:?} at {}{read_only}\n",
        status.drive,
        mountpoint.display()
    );
    if let Some(id) = status.hex_id() {
        out.push_str(&format!("  ID:          {id}\n"));
    }
    if let Some(slug) = status.slug() {
        out.push_str(&format!("  Slug:        {slug}\n"));
    }
    if let Some(network) = status.network {
        out.push_str(&format!("  Network:     {}\n", network.label()));
    }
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
        Some(c) => last_commit(c, now),
    };
    out.push_str(&format!("  Last Commit: {last}\n"));
    if let Some(error) = &status.last_error {
        out.push_str(&format!("  Last try failed, trying again: {error}\n"));
    }
    out
}

/// When the Commit was, how many Packs it uploaded and how big they were
pub fn last_commit(commit: &LastCommit, now: SystemTime) -> String {
    let ago = now.duration_since(commit.at).unwrap_or_default();
    let packs = if commit.packs == 1 { "Pack" } else { "Packs" };
    format!(
        "{} ago, {} {packs}, {}",
        human_duration(ago),
        commit.packs,
        human_bytes(commit.pack_bytes)
    )
}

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

    use slashfs_client::mount::MountState;

    use super::*;

    fn status() -> DriveStatus {
        DriveStatus {
            drive: "My Docs".to_string(),
            drive_id: Some([0xab; 32]),
            network: Some(slashfs_client::Network::Testnet),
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

        let shown = describe(&status(), Path::new("/Users/me/slashfs/d"), now);

        assert_eq!(
            shown,
            format!(
                "Drive \"My Docs\" at /Users/me/slashfs/d\n  \
                 ID:          {}\n  \
                 Slug:        my-docs\n  \
                 Network:     0G testnet\n  \
                 Pending:     1.5 MiB (a Commit is running)\n  \
                 Last Commit: 4 s ago, 1 Pack, 256.0 KiB\n",
                "ab".repeat(32)
            )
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
    fn status_leaves_out_an_id_the_mount_did_not_report_and_a_slug_the_name_has_none_of() {
        let mut s = status();
        s.drive = "日本語".to_string();
        s.drive_id = None;

        let shown = describe(&s, Path::new("/m"), SystemTime::now());

        assert!(
            shown.starts_with("Drive \"日本語\" at /m\n  Network:"),
            "{shown}"
        );
        assert!(!shown.contains("ID:"), "{shown}");
        assert!(!shown.contains("Slug:"), "{shown}");
    }

    #[test]
    fn status_says_when_an_agents_drive_is_read_only() {
        let mut s = status();
        s.read_only = true;

        let shown = describe(&s, Path::new("/m"), SystemTime::now());

        assert!(
            shown.starts_with("Drive \"My Docs\" at /m (read-only)\n"),
            "{shown}"
        );
    }
}
