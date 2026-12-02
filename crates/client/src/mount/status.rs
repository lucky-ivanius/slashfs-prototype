use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use super::AlreadyMounted;

const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveStatus {
    /// The Drive's name
    pub drive: String,
    /// Mounts started before slashfs reported it have none
    #[serde(default)]
    pub drive_id: Option<[u8; 32]>,
    /// The Network the mount Commits to. Mounts started before slashfs reported it have none
    #[serde(default)]
    pub network: Option<crate::Network>,
    pub state: MountState,
    #[serde(default)]
    pub read_only: bool,
    /// Whether the Member or Agent mounting it was removed from its Workspace, so it was unmounted
    /// and gave up what was Pending
    #[serde(default)]
    pub removed: bool,
    pub pending_bytes: u64,
    /// Whether anything at all is Pending, names and folders included, even at 0 `pending_bytes`
    pub pending: bool,
    pub committing: bool,
    pub last_commit: Option<LastCommit>,
    pub last_error: Option<String>,
}

impl DriveStatus {
    #[must_use]
    pub fn busy(&self) -> bool {
        self.pending || self.committing
    }

    /// The Drive ID in hex, if the mount reported it
    #[must_use]
    pub fn hex_id(&self) -> Option<String> {
        self.drive_id.as_ref().map(|id| crate::hex(id))
    }

    /// The Slug made from the Drive's name, if it has one
    #[must_use]
    pub fn slug(&self) -> Option<String> {
        crate::reference::slug(&self.drive)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountState {
    Mounted,
    NotMounted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastCommit {
    pub at: SystemTime,
    pub took: Duration,
    pub packs: usize,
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

pub(crate) fn socket_path(dir: &Path, tag: &str) -> PathBuf {
    dir.join(format!("{tag}.sock"))
}

pub(crate) struct StatusServer {
    path: PathBuf,
    runtime: Option<tokio::runtime::Runtime>,
}

impl Drop for StatusServer {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Answers on `path` with whatever `status` says at the time. Fails with [`AlreadyMounted`] if
/// another live mount answers there already
pub(crate) fn serve(
    path: PathBuf,
    status: impl Fn() -> DriveStatus + Send + Sync + 'static,
) -> Result<StatusServer> {
    match query(&path) {
        Ok(None) => {}
        Ok(Some(other)) => return Err(AlreadyMounted { drive: other.drive }.into()),
        Err(e) => return Err(e.context("another slashfs mount seems to be serving this Drive")),
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("making {} private", dir.display()))?;
    }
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
                let _ = stream.write_all(&line).await;
                let _ = stream.shutdown().await;
            }
        });
    }
    Ok(server)
}

/// The status of the mount answering on `path`, or `None` if no mount answers there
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
