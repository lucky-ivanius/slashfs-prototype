//! What a mount says about itself, and the socket it says it on (SPEC §5.5).
//!
//! [`DriveStatus`] is a mount's state for a front end to word: whether it is mounted, how
//! much is Pending, and when it last Committed. It carries no wording for a UI.
//!
//! A mount also answers on a Unix socket in a folder only the user can open, named after
//! the Drive's tag. Whoever connects gets one line of JSON, a [`DriveStatus`], and the
//! connection closes. That is how a second mount of the Drive on this device is refused,
//! and how another process (`slashfs status`, `slashfs unmount`) sees the mount. The socket
//! holds no data. A status carries the Drive's name, which only the user sees, and no file
//! names (SPEC §10).

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use super::AlreadyMounted;

/// How long asking a mount for its status may take.
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// What a mount says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveStatus {
    /// The Drive's name.
    pub drive: String,
    /// Whether the Drive is mounted.
    pub state: MountState,
    /// Whether it is mounted read-only, because the Agent mounting it is read-only. Every
    /// change to it fails with `EROFS`.
    #[serde(default)]
    pub read_only: bool,
    /// Whether the Member or Agent mounting it was removed from its Workspace, so it was
    /// unmounted and gave up what was Pending (ADR-0017).
    #[serde(default)]
    pub removed: bool,
    /// The Pending bytes of file content: what is not yet uploaded.
    pub pending_bytes: u64,
    /// Whether anything at all is Pending, file content or not.
    pub pending: bool,
    /// Whether a Commit is running.
    pub committing: bool,
    /// The latest Commit of this mount that landed.
    pub last_commit: Option<LastCommit>,
    /// Why the latest Commit failed, if it did: the engine's own words, for diagnostics.
    pub last_error: Option<String>,
}

impl DriveStatus {
    /// Whether the mount still has something to Commit.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.pending || self.committing
    }
}

/// Whether a Drive is mounted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountState {
    /// Mounted, and changes are Committed.
    Mounted,
    /// Not mounted (yet, or any more). What it still has Pending is being Committed.
    NotMounted,
}

/// The latest Commit that landed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastCommit {
    /// When its Head moved.
    pub at: SystemTime,
    /// How long it took.
    pub took: Duration,
    /// How many Packs it uploaded.
    pub packs: usize,
    /// The size of its Packs.
    pub pack_bytes: u64,
}

impl From<&slashfs_core::CommitRecord> for LastCommit {
    fn from(record: &slashfs_core::CommitRecord) -> Self {
        Self {
            at: record.at,
            took: record.took,
            packs: record.packs,
            pack_bytes: record.pack_bytes,
        }
    }
}

/// Where the mount of the Drive with tag `tag` answers, in `dir`.
pub(crate) fn socket_path(dir: &Path, tag: &str) -> PathBuf {
    dir.join(format!("{tag}.sock"))
}

/// Answers status requests on a socket until dropped, then removes the socket.
pub(crate) struct StatusServer {
    path: PathBuf,
    runtime: Option<tokio::runtime::Runtime>,
}

impl Drop for StatusServer {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
        // Nothing to undo if it is already gone.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Starts answering on `path` with whatever `status` says at the time.
///
/// # Errors
///
/// Returns [`AlreadyMounted`] if another live mount already answers on `path`, and another
/// error if the socket can't be made.
pub(crate) fn serve(
    path: PathBuf,
    status: impl Fn() -> DriveStatus + Send + Sync + 'static,
) -> Result<StatusServer> {
    match query(&path) {
        Ok(None) => {}
        Ok(Some(other)) => return Err(AlreadyMounted { drive: other.drive }.into()),
        Err(e) => return Err(e.context("another slashfs mount seems to be serving this Drive")),
    }
    // The folder is private before the socket exists, so nobody else can ever connect.
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("making {} private", dir.display()))?;
    }
    // A socket left behind by a mount that did not stop cleanly.
    let _ = std::fs::remove_file(&path);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("slashfs-status")
        .enable_io()
        .build()
        .context("starting the status socket")?;
    let listener = {
        let _entered = runtime.enter();
        tokio::net::UnixListener::bind(&path)
            .with_context(|| format!("listening for status requests on {}", path.display()))?
    };
    // From here on, dropping the server removes the socket.
    let server = StatusServer {
        path,
        runtime: Some(runtime),
    };
    std::fs::set_permissions(&server.path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("making {} private", server.path.display()))?;
    if let Some(runtime) = &server.runtime {
        runtime.spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut line = serde_json::to_vec(&status()).unwrap_or_default();
                line.push(b'\n');
                // A client that went away has nothing left to hear.
                let _ = stream.write_all(&line).await;
                let _ = stream.shutdown().await;
            }
        });
    }
    Ok(server)
}

/// The status of the mount answering on `path`, or `None` if no mount answers there.
///
/// # Errors
///
/// Returns an error if a mount answers but its status can't be read.
pub(crate) fn query(path: &Path) -> Result<Option<DriveStatus>> {
    let Ok(stream) = UnixStream::connect(path) else {
        return Ok(None);
    };
    stream.set_read_timeout(Some(QUERY_TIMEOUT))?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .context("reading a mount's status")?;
    Ok(Some(
        serde_json::from_str(&line).context("a mount sent a status slashfs can't read")?,
    ))
}
