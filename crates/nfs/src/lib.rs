//! The `MountAdapter` for macOS (SPEC §4.1, ADR-0001): a loopback NFSv3 server, built on
//! `nfsserve`, that serves a Drive from `slashfs-core` and is mounted with `mount_nfs`.
//!
//! [`DriveFs`] answers NFS calls from a [`DriveView`]. Reads, writes, new files and
//! folders, size changes, renames and removals all go to the view. A WRITE is answered
//! as `FILE_SYNC` as soon as its bytes are sealed in RAM (ADR-0005); the Drive's
//! Committer carries them to 0G a few seconds later. A read-only view, a read-only
//! Agent's, has every change answered `NFS3ERR_ROFS`, which apps see as `EROFS`.
//! [`mount`] holds the `mount_nfs` and `umount` side.
//!
//! macOS keeps extended attributes, Finder tags among them, in `._` AppleDouble files,
//! which are stored like any other file. A listing leaves out the ones that belong to a
//! file listed beside them, as a local disk would (SPEC §5.5, ADR-0010).
//!
//! View calls block, sometimes for up to the view's 4 s deadline, so each one runs on
//! Tokio's blocking pool and never stalls the server's other connections. A view
//! timeout becomes `NFS3ERR_IO`, which apps see as `EIO`, well before macOS would mark
//! the server "not responding" (SPEC §5.4).
//!
//! Logs never name files (SPEC §10).

pub mod mount;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use nfsserve::nfs::{
    FSF_CANSETTIME, FSF_HOMOGENEOUS, FSF_SYMLINK, fattr3, fileid3, filename3, fsinfo3, ftype3,
    nfspath3, nfsstat3, nfstime3, post_op_attr, sattr3, set_mtime, set_size3, specdata3,
};
use nfsserve::vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};
use slashfs_core::view::{Attr, DriveView, MAX_FILE_SIZE, NodeKind};
use slashfs_core::{Error, Storage};

/// The read size the server advertises in FSINFO. `nfsserve`'s default of 124 KiB caps
/// the macOS client's reads below the `rsize` mount option (ADR-0001).
pub const READ_SIZE: u32 = 1024 * 1024;

/// The write size the server advertises. Writes of 512 KiB or more stall the macOS
/// client for up to 30 s when replies are delayed (ADR-0001).
pub const WRITE_SIZE: u32 = 256 * 1024;

/// The `fsid` every node reports: "slashfs" in ASCII.
const FSID: u64 = 0x0073_6c61_7368_6673;

/// An `nfsserve` file system that serves one Drive.
pub struct DriveFs<S> {
    view: Arc<DriveView<S>>,
    uid: u32,
    gid: u32,
}

impl<S: Storage + Send + Sync + 'static> DriveFs<S> {
    /// Serves the Drive behind `view`. Files belong to the user running the server.
    #[must_use]
    pub fn new(view: Arc<DriveView<S>>) -> Self {
        // SAFETY: getuid and getgid cannot fail and touch no memory.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        Self { view, uid, gid }
    }

    /// Runs a view call on the blocking pool and maps its error to an NFS status.
    async fn call<T: Send + 'static>(
        &self,
        op: &'static str,
        f: impl FnOnce(&DriveView<S>) -> slashfs_core::Result<T> + Send + 'static,
    ) -> Result<T, nfsstat3> {
        let view = Arc::clone(&self.view);
        match tokio::task::spawn_blocking(move || f(&view)).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(err)) => Err(status_for(op, &err)),
            Err(_) => {
                // The panic message is not logged: it could hold a file name.
                tracing::error!(op, "view call panicked");
                Err(nfsstat3::NFS3ERR_IO)
            }
        }
    }

    fn fattr(&self, attr: Attr) -> fattr3 {
        let (ftype, mode, nlink, size) = match attr.kind {
            NodeKind::Dir => (ftype3::NF3DIR, 0o755, 2, 4096),
            NodeKind::File => (ftype3::NF3REG, 0o644, 1, attr.size),
        };
        let time = nfs_time(attr.mtime);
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
            atime: time,
            mtime: time,
            ctime: time,
        }
    }

    /// Applies the size and modification time an NFS call asks for, if any. Owners and
    /// modes are not kept: every file belongs to the user running the server.
    async fn apply(&self, op: &'static str, id: fileid3, attr: &sattr3) -> Result<Attr, nfsstat3> {
        let size = match attr.size {
            set_size3::size(size) => Some(size),
            set_size3::Void => None,
        };
        let mtime = match attr.mtime {
            set_mtime::SET_TO_CLIENT_TIME(t) => Some(system_time(t)),
            set_mtime::SET_TO_SERVER_TIME => Some(SystemTime::now()),
            set_mtime::DONT_CHANGE => None,
        };
        self.call(op, move |v| v.set_attr(id, size, mtime)).await
    }
}

/// An NFS timestamp for `time`.
fn nfs_time(time: SystemTime) -> nfstime3 {
    let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    nfstime3 {
        seconds: u32::try_from(since_epoch.as_secs()).unwrap_or(u32::MAX),
        nseconds: since_epoch.subsec_nanos(),
    }
}

/// The time an NFS timestamp names.
fn system_time(time: nfstime3) -> SystemTime {
    UNIX_EPOCH + Duration::new(u64::from(time.seconds), time.nseconds.min(999_999_999))
}

/// The NFS status for a view error. Failures that are not the caller's fault are logged,
/// without the file name the error may carry.
fn status_for(op: &str, err: &Error) -> nfsstat3 {
    match err {
        Error::NotFound(_) => nfsstat3::NFS3ERR_NOENT,
        Error::UnknownNode(_) => nfsstat3::NFS3ERR_STALE,
        Error::WrongKind { expected, .. } if *expected == "directory" => nfsstat3::NFS3ERR_NOTDIR,
        Error::WrongKind { .. } => nfsstat3::NFS3ERR_ISDIR,
        Error::Exists(_) => nfsstat3::NFS3ERR_EXIST,
        Error::NotEmpty(_) => nfsstat3::NFS3ERR_NOTEMPTY,
        Error::InvalidName(_) | Error::InvalidMove => nfsstat3::NFS3ERR_INVAL,
        Error::NameTooLong => nfsstat3::NFS3ERR_NAMETOOLONG,
        Error::TooLarge => nfsstat3::NFS3ERR_FBIG,
        Error::ReadOnly => nfsstat3::NFS3ERR_ROFS,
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
        Error::WritesStopped => {
            // The only case where a full buffer is not simply waited out: no Commit can
            // ever make room, so waiting would hang the app for good.
            tracing::warn!(op, "the Pending buffer is full and no Commit can free it");
            nfsstat3::NFS3ERR_IO
        }
        _ => {
            tracing::error!(op, error = err_kind(err), "view error");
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
        Error::Internal(what) => what,
        _ => "unexpected error",
    }
}

/// A name from the wire as UTF-8, to look up. Manifest names are always UTF-8, so a name
/// that is not cannot exist in the Drive.
fn utf8(name: &filename3) -> Result<String, nfsstat3> {
    String::from_utf8(name.0.clone()).map_err(|_| nfsstat3::NFS3ERR_NOENT)
}

/// A name from the wire as UTF-8, for a new file or folder. Manifest names are UTF-8, so
/// one that is not cannot be stored.
fn new_name(name: &filename3) -> Result<String, nfsstat3> {
    String::from_utf8(name.0.clone()).map_err(|_| nfsstat3::NFS3ERR_INVAL)
}

/// The prefix macOS gives the AppleDouble file that holds another file's extended
/// attributes on a file system without them, such as NFSv3.
const APPLEDOUBLE_PREFIX: &str = "._";

/// A folder's entries without the AppleDouble files of entries listed next to them.
///
/// macOS keeps each file's extended attributes (Finder tags, `com.apple.provenance`) in a
/// `._<name>` file beside it, and opens it by name, so it is stored like any other file
/// (SPEC §5.5). On a local disk those attributes are invisible, and tools expect that: a
/// `git clone` would see a `._` file for every file it wrote as untracked. So a listing
/// leaves out each `._<name>` whose `<name>` it lists. An orphan stays listed, because
/// before the kernel removes a folder it lists it and removes the orphans it finds.
fn without_attached_appledouble(
    entries: Vec<slashfs_core::view::DirEntry>,
) -> impl Iterator<Item = slashfs_core::view::DirEntry> {
    let hidden: Vec<bool> = {
        let names: HashSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        entries
            .iter()
            .map(|e| {
                e.name
                    .strip_prefix(APPLEDOUBLE_PREFIX)
                    .is_some_and(|owner| names.contains(owner))
            })
            .collect()
    };
    entries
        .into_iter()
        .zip(hidden)
        .filter_map(|(entry, hidden)| (!hidden).then_some(entry))
}

#[async_trait]
impl<S: Storage + Send + Sync + 'static> NFSFileSystem for DriveFs<S> {
    fn capabilities(&self) -> VFSCapabilities {
        // A read-only Agent's Drive: the server answers every change `NFS3ERR_ROFS`, which
        // apps see as `EROFS` (ADR-0018).
        if self.view.is_read_only() {
            VFSCapabilities::ReadOnly
        } else {
            VFSCapabilities::ReadWrite
        }
    }

    fn root_dir(&self) -> fileid3 {
        self.view.root()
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

    async fn setattr(&self, id: fileid3, setattr: sattr3) -> Result<fattr3, nfsstat3> {
        let attr = self.apply("setattr", id, &setattr).await?;
        Ok(self.fattr(attr))
    }

    async fn read(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        self.call("read", move |r| r.read(id, offset, count)).await
    }

    async fn write(&self, id: fileid3, offset: u64, data: &[u8]) -> Result<fattr3, nfsstat3> {
        let data = data.to_vec();
        let attr = self
            .call("write", move |v| v.write(id, offset, &data))
            .await?;
        Ok(self.fattr(attr))
    }

    async fn create(
        &self,
        dirid: fileid3,
        filename: &filename3,
        attr: sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let name = new_name(filename)?;
        let made = self
            .call("create", move |v| v.create_file(dirid, &name, false))
            .await?;
        let made = self.apply("create", made.id, &attr).await?;
        Ok((made.id, self.fattr(made)))
    }

    async fn create_exclusive(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> Result<fileid3, nfsstat3> {
        let name = new_name(filename)?;
        let made = self
            .call("create", move |v| v.create_file(dirid, &name, true))
            .await?;
        Ok(made.id)
    }

    async fn mkdir(
        &self,
        dirid: fileid3,
        dirname: &filename3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let name = new_name(dirname)?;
        let made = self.call("mkdir", move |v| v.mkdir(dirid, &name)).await?;
        Ok((made.id, self.fattr(made)))
    }

    async fn remove(&self, dirid: fileid3, filename: &filename3) -> Result<(), nfsstat3> {
        let name = utf8(filename)?;
        self.call("remove", move |v| v.remove(dirid, &name)).await
    }

    async fn rename(
        &self,
        from_dirid: fileid3,
        from_filename: &filename3,
        to_dirid: fileid3,
        to_filename: &filename3,
    ) -> Result<(), nfsstat3> {
        let from = utf8(from_filename)?;
        let to = new_name(to_filename)?;
        self.call("rename", move |v| {
            v.rename(from_dirid, &from, to_dirid, &to)
        })
        .await
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        let listing = self.call("readdir", move |r| r.list(dirid)).await?;
        // Entries come ordered by node number, which doubles as the paging cookie.
        let mut rest = without_attached_appledouble(listing)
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
        // Drives hold no symlinks (the Manifest has no kind for them).
        Err(nfsstat3::NFS3ERR_NOTSUPP)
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
            maxfilesize: MAX_FILE_SIZE,
            time_delta: nfstime3 {
                seconds: 0,
                nseconds: 1_000_000,
            },
            properties: FSF_SYMLINK | FSF_HOMOGENEOUS | FSF_CANSETTIME,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_to_a_read_only_drive_is_answered_as_erofs() {
        assert!(matches!(
            status_for("write", &Error::ReadOnly),
            nfsstat3::NFS3ERR_ROFS
        ));
    }
}
