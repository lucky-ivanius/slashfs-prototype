//! The platform's way to put a Drive in front of apps: the mount adapter (SPEC §4.1).
//!
//! On macOS that is a loopback NFS server and `mount_nfs` (ADR-0001), in
//! [`crate::macos::NfsMounts`]. The adapter serves a [`DriveView`] and mounts it, lists the
//! Drives mounted on the device, and unmounts them. It knows nothing about leases, Commits
//! or the status socket.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use slashfs_core::Storage;
use slashfs_core::view::DriveView;

/// A Drive mounted on this device, as the mount table lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedDrive {
    /// The Drive's tag (see [`drive_tag`](super::drive_tag)), which names its export and its
    /// status socket.
    pub tag: String,
    /// Where it is mounted.
    pub mountpoint: PathBuf,
}

/// Whatever is mounted at a path, of any kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedAt {
    /// What is mounted there, as the mount table names it.
    pub source: String,
    /// The tag of the slashfs Drive mounted there, or `None` if it is not one.
    pub drive_tag: Option<String>,
}

/// How a served mount is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Serving {
    /// Still mounted and served.
    Mounted,
    /// Unmounted, by the Client or by the user (`umount`, Eject in Finder).
    Unmounted,
    /// The server stopped while the Drive was mounted, for the reason given.
    Stopped(String),
}

/// A Drive an adapter is serving. Dropping it stops the server.
pub trait ServedMount: Send {
    /// How the mount is doing now.
    ///
    /// # Errors
    ///
    /// Returns an error if the platform can't say, for example because the mount table
    /// can't be read.
    fn check(&mut self) -> Result<Serving>;
}

/// The platform's mount adapter.
pub trait MountAdapter: Send + Sync + 'static {
    /// What [`serve`](Self::serve) returns.
    type Served: ServedMount;

    /// Serves `view` and mounts it at `mountpoint`, read-only if `read_only`. `tag` names
    /// the Drive's export, so the mount can be found again in the mount table.
    ///
    /// # Errors
    ///
    /// Returns an error if the server can't start or the mount fails.
    fn serve<S: Storage + Send + Sync + 'static>(
        &self,
        view: Arc<DriveView<S>>,
        tag: &str,
        mountpoint: &Path,
        read_only: bool,
    ) -> Result<Self::Served>;

    /// Unmounts whatever is mounted at `mountpoint`. With `force`, it unmounts even if
    /// files are open on it, and calls on them fail from then on.
    ///
    /// # Errors
    ///
    /// Returns an error if the unmount fails, for example because files are open and
    /// `force` is off.
    fn unmount(&self, mountpoint: &Path, force: bool) -> io::Result<()>;

    /// Every slashfs Drive mounted on this device.
    ///
    /// # Errors
    ///
    /// Returns an error if the mount table can't be read.
    fn drives(&self) -> io::Result<Vec<MountedDrive>>;

    /// Whatever is mounted at `mountpoint`, compared as given (so pass the path the mount
    /// table would list).
    ///
    /// # Errors
    ///
    /// Returns an error if the mount table can't be read.
    fn mounted_at(&self, mountpoint: &Path) -> io::Result<Option<MountedAt>>;
}
