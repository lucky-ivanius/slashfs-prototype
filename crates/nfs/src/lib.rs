//! The `MountAdapter` for macOS (SPEC §4.1, ADR-0001): a loopback NFSv3 server, built on
//! `nfsserve`, that serves a Drive from `slashfs-core` and is mounted with `mount_nfs`.
//!
//! [`DriveFs`] answers NFS calls from a [`DriveReader`]. The mount is read-only for now
//! (issue #6): every change is refused with `NFS3ERR_ROFS`. [`mount`] holds the
//! `mount_nfs` and `umount` side.
//!
//! Reader calls block, sometimes for up to the reader's 4 s deadline, so each one runs on
//! Tokio's blocking pool and never stalls the server's other connections. A reader
//! timeout becomes `NFS3ERR_IO`, which apps see as `EIO`, well before macOS would mark
//! the server "not responding" (SPEC §5.4).
//!
//! Logs never name files (SPEC §10).

pub mod mount;

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nfsserve::nfs::{
    FSF_HOMOGENEOUS, FSF_SYMLINK, fattr3, fileid3, filename3, fsinfo3, ftype3, nfspath3, nfsstat3,
    nfstime3, post_op_attr, sattr3, specdata3,
};
use nfsserve::vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};
use slashfs_core::reader::{Attr, DriveReader, NodeKind};
use slashfs_core::{Error, Storage};

/// The read size the server advertises in FSINFO. `nfsserve`'s default of 124 KiB caps
/// the macOS client's reads below the `rsize` mount option (ADR-0001).
pub const READ_SIZE: u32 = 1024 * 1024;

/// The write size the server advertises. Writes of 512 KiB or more stall the macOS
/// client for up to 30 s when replies are delayed (ADR-0001). Nothing writes yet.
pub const WRITE_SIZE: u32 = 256 * 1024;

/// The `fsid` every node reports: "slashfs" in ASCII.
const FSID: u64 = 0x0073_6c61_7368_6673;

/// An `nfsserve` file system that serves one Drive, read-only.
pub struct DriveFs<S> {
    reader: Arc<DriveReader<S>>,
    uid: u32,
    gid: u32,
    /// Every node's timestamps. The Manifest stores none yet, and a read-only mount
    /// never changes, so the time the server started is as good as any.
    started: nfstime3,
}

impl<S: Storage + Send + Sync + 'static> DriveFs<S> {
    /// Serves the Drive behind `reader`. Files belong to the user running the server.
    #[must_use]
    pub fn new(reader: Arc<DriveReader<S>>) -> Self {
        // SAFETY: getuid and getgid cannot fail and touch no memory.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Self {
            reader,
            uid,
            gid,
            started: nfstime3 {
                seconds: u32::try_from(since_epoch.as_secs()).unwrap_or(u32::MAX),
                nseconds: since_epoch.subsec_nanos(),
            },
        }
    }

    /// Runs a reader call on the blocking pool and maps its error to an NFS status.
    async fn call<T: Send + 'static>(
        &self,
        op: &'static str,
        f: impl FnOnce(&DriveReader<S>) -> slashfs_core::Result<T> + Send + 'static,
    ) -> Result<T, nfsstat3> {
        let reader = Arc::clone(&self.reader);
        match tokio::task::spawn_blocking(move || f(&reader)).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(err)) => Err(status_for(op, &err)),
            Err(_) => {
                // The panic message is not logged: it could hold a file name.
                tracing::error!(op, "reader call panicked");
                Err(nfsstat3::NFS3ERR_IO)
            }
        }
    }

    fn fattr(&self, attr: Attr) -> fattr3 {
        let (ftype, mode, nlink, size) = match attr.kind {
            NodeKind::Dir => (ftype3::NF3DIR, 0o555, 2, 4096),
            NodeKind::File => (ftype3::NF3REG, 0o444, 1, attr.size),
        };
        fattr3 {
            ftype,
            mode,
            nlink,
            uid: self.uid,
            gid: self.gid,
            size,
            // Disk space used on this Mac: none, since Drive data lives only in RAM. Finder
            // shows it as "on disk"; `stat`'s block count ignores it (SPEC §8).
            used: 0,
            rdev: specdata3::default(),
            fsid: FSID,
            fileid: attr.id,
            atime: self.started,
            mtime: self.started,
            ctime: self.started,
        }
    }
}

/// The NFS status for a reader error. Failures that are not the caller's fault are
/// logged, without the file name the error may carry.
fn status_for(op: &str, err: &Error) -> nfsstat3 {
    match err {
        Error::NotFound(_) => nfsstat3::NFS3ERR_NOENT,
        Error::UnknownNode(_) => nfsstat3::NFS3ERR_STALE,
        Error::WrongKind { expected, .. } if *expected == "directory" => nfsstat3::NFS3ERR_NOTDIR,
        Error::WrongKind { .. } => nfsstat3::NFS3ERR_ISDIR,
        Error::Timeout => {
            tracing::warn!(op, "0G did not answer in time; replying EIO");
            nfsstat3::NFS3ERR_IO
        }
        Error::Storage(message) => {
            tracing::warn!(op, error = %message, "0G read failed");
            nfsstat3::NFS3ERR_IO
        }
        Error::Decrypt => {
            tracing::error!(op, "a Chunk or Manifest node failed to decrypt");
            nfsstat3::NFS3ERR_IO
        }
        _ => {
            tracing::error!(op, error = err_kind(err), "reader error");
            nfsstat3::NFS3ERR_IO
        }
    }
}

/// A short, name-free description of an error for logs.
fn err_kind(err: &Error) -> &'static str {
    match err {
        Error::Manifest(_) => "malformed Manifest node",
        Error::InvalidRef { .. } => "invalid Manifest reference",
        Error::RangeOutOfBounds { .. } => "read past a Chunk list",
        _ => "unexpected error",
    }
}

/// A name from the wire as UTF-8. Manifest names are always UTF-8, so a name that is not
/// cannot exist in the Drive.
fn utf8(name: &filename3) -> Result<String, nfsstat3> {
    String::from_utf8(name.0.clone()).map_err(|_| nfsstat3::NFS3ERR_NOENT)
}

#[async_trait]
impl<S: Storage + Send + Sync + 'static> NFSFileSystem for DriveFs<S> {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::ReadOnly
    }

    fn root_dir(&self) -> fileid3 {
        self.reader.root()
    }

    async fn lookup(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        match filename.0.as_slice() {
            b"." => {
                self.call("lookup", move |r| r.getattr(dirid).map(|_| dirid))
                    .await
            }
            b".." => self.call("lookup", move |r| r.parent(dirid)).await,
            _ => {
                let name = utf8(filename)?;
                self.call("lookup", move |r| r.lookup(dirid, &name)).await
            }
        }
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        let attr = self.call("getattr", move |r| r.getattr(id)).await?;
        Ok(self.fattr(attr))
    }

    async fn setattr(&self, _id: fileid3, _setattr: sattr3) -> Result<fattr3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn read(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        self.call("read", move |r| r.read(id, offset, count)).await
    }

    async fn write(&self, _id: fileid3, _offset: u64, _data: &[u8]) -> Result<fattr3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn create(
        &self,
        _dirid: fileid3,
        _filename: &filename3,
        _attr: sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn create_exclusive(
        &self,
        _dirid: fileid3,
        _filename: &filename3,
    ) -> Result<fileid3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn mkdir(
        &self,
        _dirid: fileid3,
        _dirname: &filename3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn remove(&self, _dirid: fileid3, _filename: &filename3) -> Result<(), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn rename(
        &self,
        _from_dirid: fileid3,
        _from_filename: &filename3,
        _to_dirid: fileid3,
        _to_filename: &filename3,
    ) -> Result<(), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        let listing = self.call("readdir", move |r| r.list(dirid)).await?;
        // Entries come ordered by node number, which doubles as the paging cookie.
        let mut rest = listing
            .into_iter()
            .filter(|e| e.attr.id > start_after)
            .peekable();
        let entries: Vec<DirEntry> = rest
            .by_ref()
            .take(max_entries)
            .map(|e| DirEntry {
                fileid: e.attr.id,
                name: e.name.into_bytes().into(),
                attr: self.fattr(e.attr),
            })
            .collect();
        let end = rest.peek().is_none();
        Ok(ReadDirResult { entries, end })
    }

    async fn symlink(
        &self,
        _dirid: fileid3,
        _linkname: &filename3,
        _symlink: &nfspath3,
        _attr: &sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_ROFS)
    }

    async fn readlink(&self, _id: fileid3) -> Result<nfspath3, nfsstat3> {
        // Drives hold no symlinks.
        Err(nfsstat3::NFS3ERR_INVAL)
    }

    async fn fsinfo(&self, root_fileid: fileid3) -> Result<fsinfo3, nfsstat3> {
        let attr = self.getattr(root_fileid).await?;
        Ok(fsinfo3 {
            obj_attributes: post_op_attr::attributes(attr),
            rtmax: READ_SIZE,
            rtpref: READ_SIZE,
            rtmult: READ_SIZE,
            wtmax: WRITE_SIZE,
            wtpref: WRITE_SIZE,
            wtmult: WRITE_SIZE,
            dtpref: READ_SIZE,
            maxfilesize: 128 * 1024 * 1024 * 1024,
            time_delta: nfstime3 {
                seconds: 0,
                nseconds: 1_000_000,
            },
            properties: FSF_SYMLINK | FSF_HOMOGENEOUS,
        })
    }
}
