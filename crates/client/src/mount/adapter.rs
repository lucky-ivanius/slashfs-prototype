use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use slashfs_core::Storage;
use slashfs_core::view::DriveView;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedDrive {
    pub tag: String,
    pub mountpoint: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountedAt {
    pub source: String,
    pub drive_tag: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Serving {
    Mounted,
    Unmounted,
    Stopped(String),
}

/// A Drive an adapter is serving. Dropping it stops the server
pub trait ServedMount: Send {
    fn check(&mut self) -> Result<Serving>;
}

pub trait MountAdapter: Send + Sync + 'static {
    type Served: ServedMount;

    /// Serves `view` and mounts it at `mountpoint`. `tag` names the export, so the mount can be
    /// found again in the mount table
    fn serve<S: Storage + Send + Sync + 'static>(
        &self,
        view: Arc<DriveView<S>>,
        tag: &str,
        mountpoint: &Path,
    ) -> Result<Self::Served>;

    /// With `force`, unmounts even with files open, and calls on those files fail from then on
    fn unmount(&self, mountpoint: &Path, force: bool) -> io::Result<()>;

    fn drives(&self) -> io::Result<Vec<MountedDrive>>;

    /// Whatever is mounted at `mountpoint`, compared as given, so pass the path the mount table
    /// lists
    fn mounted_at(&self, mountpoint: &Path) -> io::Result<Option<MountedAt>>;
}
