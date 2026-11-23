//! What a mount says about itself, and the socket it says it on (SPEC §5.5).
//!
//! [`DriveStatus`] is a mount's state for a front end to word: whether it is writable, how
//! much is Pending, when it last Committed, and how a take-over is going. It carries no
//! wording for a UI.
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
    /// Whether the Drive is mounted, and whether it takes changes.
    pub state: MountState,
    /// How a take-over of the Drive is going, if one is.
    pub take_over: Option<TakeOverPhase>,
    /// The Pending bytes of file content: what is not yet uploaded.
    pub pending_bytes: u64,
    /// Whether anything at all is Pending, file content or not.
    pub pending: bool,
    /// Whether a Commit is running.
    pub committing: bool,
    /// Whether Commits have stopped, because another writer moved the Head or took the
    /// Writer Lease. What is Pending can't be Committed then.
    pub blocked: bool,
    /// The latest Commit of this mount that landed.
    pub last_commit: Option<LastCommit>,
    /// On a read-only mount, since when the Head it shows is known to have been the
    /// Drive's latest: when the mount read it, or when its own last Commit landed. The
    /// Coordinator keeps no time for a Head, so this is not when the Head was made.
    pub head_as_of: Option<SystemTime>,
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

/// Whether a Drive is mounted, and whether it takes changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountState {
    /// Mounted, and changes are Committed.
    Writable,
    /// Mounted, but it takes no changes.
    ReadOnly(ReadOnlyReason),
    /// Not mounted (yet, or any more). What it still has Pending is being Committed.
    NotMounted,
}

/// Why a mount takes no changes (SPEC §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadOnlyReason {
    /// Another holder has the Writer Lease: it was mounted for writing elsewhere when this
    /// mount started, or this mount handed the lease over.
    HeldElsewhere,
    /// This mount lost the Writer Lease while it could not renew it, as when offline.
    /// What it has Pending can't be Committed.
    LeaseLost,
}

/// How a take-over is going (SPEC §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TakeOverPhase {
    /// This device asked for the Writer Lease, and waits while the holder Commits what it
    /// has Pending. If the holder has stopped, its lease runs out in `lease_expires_in`.
    Waiting {
        /// How long the holder's lease had left when this device asked.
        lease_expires_in: Duration,
    },
    /// Another device asked for the Writer Lease. This mount is read-only from now on, and
    /// Commits what it has Pending before it lets go.
    HandingOver,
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
