//! `slashfs status`, and how a mount answers it (SPEC §5.5).
//!
//! A mount listens on a Unix socket in a folder of the user's temporary folder that only
//! the user can open, named after the Drive's export tag. Whoever connects gets
//! one line of JSON, a [`Report`], and the connection closes. `slashfs status` asks every
//! mounted Drive this way, and `slashfs unmount` asks until the mount has Committed
//! everything and gone.
//!
//! The socket holds no data: it is a name to connect to. A report carries the Drive's
//! name, which only the user sees, and no file names (SPEC §10).

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use slashfs_core::Status;
use tokio::io::AsyncWriteExt;

/// How long asking a mount for its report may take.
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// Where the mount of the Drive with export tag `tag` answers.
pub fn socket_path(tag: &str) -> PathBuf {
    user_temp_dir().join("slashfs").join(format!("{tag}.sock"))
}

/// The user's private temporary folder, as macOS names it (`_CS_DARWIN_USER_TEMP_DIR`),
/// whatever `TMPDIR` says. A mount the launchd agent runs may have no `TMPDIR`, and it
/// must answer where `slashfs status` in a terminal looks.
fn user_temp_dir() -> PathBuf {
    let mut buf = vec![0u8; 1024];
    // SAFETY: `buf` is writable for `buf.len()` bytes, which is the length passed.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    // `len` counts the NUL; 0 means macOS has no answer, and more than fits means it did
    // not fit.
    if len == 0 || len > buf.len() {
        return std::env::temp_dir();
    }
    buf.truncate(len - 1);
    match String::from_utf8(buf) {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => std::env::temp_dir(),
    }
}

/// What a mount says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The Drive's name.
    pub drive: String,
    /// Whether the mount is read-only, because another Mac holds the Writer Lease. Missing
    /// from a mount of a slashfs that had no Writer Lease, which was always writable.
    #[serde(default)]
    pub read_only: bool,
    /// The Pending bytes of file content.
    pub pending_bytes: u64,
    /// Whether anything at all is Pending.
    pub pending: bool,
    /// Whether a Commit is running.
    pub committing: bool,
    /// Whether Commits have stopped because another writer moved the Head or took the
    /// Writer Lease. `last_error` says which.
    pub blocked: bool,
    /// The latest Commit that landed.
    pub last_commit: Option<LastCommit>,
    /// Why the latest Commit failed, if it did.
    pub last_error: Option<String>,
}

/// The latest Commit that landed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastCommit {
    /// When its Head moved, in seconds since the Unix epoch.
    pub at_unix_secs: u64,
    /// How long it took, in milliseconds.
    pub took_ms: u64,
    /// How many Packs it uploaded.
    pub packs: usize,
    /// The size of its Packs.
    pub pack_bytes: u64,
}

impl Report {
    /// The report for Drive `drive` in `status`.
    pub fn new(drive: &str, status: &Status) -> Self {
        Self {
            drive: drive.to_string(),
            read_only: status.read_only,
            pending_bytes: status.pending_bytes,
            pending: status.pending,
            committing: status.committing,
            blocked: status.blocked,
            last_commit: status.last_commit.as_ref().map(|c| LastCommit {
                at_unix_secs: c
                    .at
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                took_ms: u64::try_from(c.took.as_millis()).unwrap_or(u64::MAX),
                packs: c.packs,
                pack_bytes: c.pack_bytes,
            }),
            last_error: status.last_error.clone(),
        }
    }

    /// Whether the mount still has something to Commit.
    pub fn busy(&self) -> bool {
        self.pending || self.committing
    }

    /// The report as `slashfs status` shows it, under a heading naming the mountpoint.
    pub fn describe(&self, mountpoint: &Path, now: SystemTime) -> String {
        let mut out = format!("Drive {:?} at {}\n", self.drive, mountpoint.display());
        let pending = match (self.pending, self.pending_bytes) {
            (false, _) => "nothing".to_string(),
            (true, 0) => "no file content, only names or sizes".to_string(),
            (true, n) => human_bytes(n),
        };
        let running = if self.committing {
            " (a Commit is running)"
        } else {
            ""
        };
        out.push_str(&format!("  Pending:     {pending}{running}\n"));
        let last = match &self.last_commit {
            None => "none since this mount started".to_string(),
            Some(c) => {
                let at = UNIX_EPOCH + Duration::from_secs(c.at_unix_secs);
                let ago = now.duration_since(at).unwrap_or_default();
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
        if self.read_only {
            out.push_str("  Read-only:   another Mac holds the Drive's Writer Lease\n");
        }
        if self.blocked {
            let why = self
                .last_error
                .as_deref()
                .unwrap_or("another Commit moved the Drive's Head");
            out.push_str(&format!(
                "  Commits stopped: {why}, so what is Pending here cannot be Committed\n"
            ));
        } else if let Some(error) = &self.last_error {
            out.push_str(&format!("  Last try failed, trying again: {error}\n"));
        }
        out
    }
}

/// Answers status requests on a socket until dropped, then removes the socket.
pub struct StatusServer {
    path: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StatusServer {
    fn drop(&mut self) {
        self.task.abort();
        // Nothing to undo if it is already gone.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Starts answering on `path` with whatever `report` says at the time. Must be called
/// inside a Tokio runtime.
///
/// # Errors
///
/// Returns an error if another live mount already answers on `path`, which means the
/// Drive is already mounted on this Mac, or if the socket cannot be made.
pub fn serve(
    path: PathBuf,
    report: impl Fn() -> Report + Send + Sync + 'static,
) -> Result<StatusServer> {
    match query(&path) {
        Ok(None) => {}
        Ok(Some(other)) => bail!("Drive {:?} is already mounted on this Mac", other.drive),
        Err(e) => {
            return Err(e.context("another slashfs mount seems to be serving this Drive"));
        }
    }
    // The folder is private before the socket exists, so nobody else can ever connect.
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("making {} private", dir.display()))?;
    }
    // A socket left behind by a mount that did not stop cleanly.
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path)
        .with_context(|| format!("listening for `slashfs status` on {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("making {} private", path.display()))?;
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut line = serde_json::to_vec(&report()).unwrap_or_default();
            line.push(b'\n');
            // A client that went away has nothing left to tell.
            let _ = stream.write_all(&line).await;
            let _ = stream.shutdown().await;
        }
    });
    Ok(StatusServer { path, task })
}

/// The report of the mount answering on `path`, or `None` if no mount answers there.
///
/// # Errors
///
/// Returns an error if a mount answers but its report cannot be read.
pub fn query(path: &Path) -> Result<Option<Report>> {
    let Ok(stream) = UnixStream::connect(path) else {
        return Ok(None);
    };
    stream.set_read_timeout(Some(QUERY_TIMEOUT))?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .context("reading a mount's status")?;
    Ok(Some(
        serde_json::from_str(&line).context("a mount sent a status slashfs cannot read")?,
    ))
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
    use super::*;

    #[test]
    fn the_socket_is_in_the_users_temp_folder_whatever_tmpdir_says() {
        // What macOS itself names that folder, from a process with no TMPDIR, as a launchd
        // agent may run.
        let output = std::process::Command::new("/usr/bin/getconf")
            .arg("DARWIN_USER_TEMP_DIR")
            .env_remove("TMPDIR")
            .output()
            .unwrap();
        let expected = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());

        assert_eq!(
            socket_path("ab12cd34"),
            expected.join("slashfs").join("ab12cd34.sock")
        );
    }

    fn report() -> Report {
        Report {
            drive: "Drive".to_string(),
            read_only: false,
            pending_bytes: 3 * 1024 * 1024 / 2,
            pending: true,
            committing: true,
            blocked: false,
            last_commit: Some(LastCommit {
                at_unix_secs: 1_000,
                took_ms: 4_200,
                packs: 1,
                pack_bytes: 256 * 1024,
            }),
            last_error: None,
        }
    }

    #[test]
    fn status_shows_pending_bytes_and_when_the_last_commit_happened() {
        let now = UNIX_EPOCH + Duration::from_secs(1_004);

        let shown = report().describe(Path::new("/Users/me/slashfs/Drive"), now);

        assert_eq!(
            shown,
            "Drive \"Drive\" at /Users/me/slashfs/Drive\n  \
             Pending:     1.5 MiB (a Commit is running)\n  \
             Last Commit: 4 s ago, 1 Pack, 256.0 KiB\n"
        );
    }

    #[test]
    fn status_says_when_nothing_is_pending_and_why_commits_fail() {
        let mut r = report();
        r.pending = false;
        r.pending_bytes = 0;
        r.committing = false;
        r.last_commit = None;
        r.last_error = Some("storage error: offline".to_string());

        let shown = r.describe(Path::new("/m"), SystemTime::now());

        assert!(shown.contains("Pending:     nothing\n"), "{shown}");
        assert!(shown.contains("none since this mount started"), "{shown}");
        assert!(
            shown.contains("trying again: storage error: offline"),
            "{shown}"
        );
    }

    #[test]
    fn status_says_a_drive_is_read_only_because_another_mac_holds_the_writer_lease() {
        let mut r = report();
        r.read_only = true;

        let shown = r.describe(Path::new("/m"), SystemTime::now());

        assert!(
            shown.contains("  Read-only:   another Mac holds the Drive's Writer Lease\n"),
            "{shown}"
        );
        assert!(
            !report()
                .describe(Path::new("/m"), SystemTime::now())
                .contains("Read-only")
        );
    }

    #[test]
    fn status_says_why_commits_stopped() {
        let mut r = report();
        r.blocked = true;
        r.last_error = Some("this device no longer holds the Drive's Writer Lease".to_string());

        let shown = r.describe(Path::new("/m"), SystemTime::now());

        assert!(
            shown.contains(
                "  Commits stopped: this device no longer holds the Drive's Writer Lease, so \
                 what is Pending here cannot be Committed\n"
            ),
            "{shown}"
        );
    }

    #[test]
    fn a_report_from_a_mount_that_knows_no_writer_lease_reads_as_writable() {
        let mut json = serde_json::to_value(report()).unwrap();
        json.as_object_mut().unwrap().remove("read_only");

        let read: Report = serde_json::from_value(json).unwrap();

        assert!(!read.read_only);
    }

    #[test]
    fn a_mount_answers_on_its_socket_and_the_socket_goes_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slashfs").join("test.sock");
        // The server answers on the runtime's own thread, as a mount's does.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let _guard = runtime.enter();
        assert_eq!(query(&path).unwrap(), None);

        let server = serve(path.clone(), report).unwrap();

        assert_eq!(query(&path).unwrap(), Some(report()));
        assert!(
            serve(path.clone(), report).is_err(),
            "a second mount is refused"
        );

        let folder = std::fs::metadata(path.parent().unwrap()).unwrap();
        assert_eq!(folder.permissions().mode() & 0o777, 0o700);
        drop(server);
        assert!(!path.exists());
        assert_eq!(query(&path).unwrap(), None);
    }
}
