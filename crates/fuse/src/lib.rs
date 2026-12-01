//! A FUSE 3 file system that serves a Drive, the `MountAdapter` for Linux

#![cfg(target_os = "linux")]

pub mod mount;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use fuser::{
    Errno, FileAttr, FileHandle, FileType, Filesystem, FopenFlags, Generation, INodeNo, InitFlags,
    KernelConfig, LockOwner, OpenAccMode, OpenFlags, Owner, RenameFlags, ReplyAttr, ReplyCreate,
    ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request,
    TimeOrNow, WriteFlags,
};
use slashfs_core::view::{
    Attr, DriveView, MAX_NAME_BYTES, NodeId, NodeKind, without_attached_appledouble,
};
use slashfs_core::{Error, Storage};

/// How long the kernel may trust a name or attributes, so another writer's change shows
/// within a second
const TTL: Duration = Duration::from_secs(1);

const IO_SIZE: u32 = 1024 * 1024;

const BLOCK_SIZE: u32 = 128 * 1024;

/// A removed file that is still open moves to this name plus its node number in hex, in the
/// Drive's root
const HIDDEN_PREFIX: &str = ".fuse_hidden";

pub struct DriveFs<S> {
    view: Arc<DriveView<S>>,
    uid: u32,
    gid: u32,
    handles: Mutex<Handles>,
    ended: Arc<AtomicBool>,
}

#[derive(Default)]
struct Handles {
    open: HashMap<NodeId, u32>,
    hidden: HashMap<NodeId, String>,
}

impl<S: Storage + Send + Sync + 'static> DriveFs<S> {
    #[must_use]
    pub fn new(view: Arc<DriveView<S>>) -> Self {
        // SAFETY: getuid and getgid cannot fail and touch no memory.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        Self {
            view,
            uid,
            gid,
            handles: Mutex::default(),
            ended: Arc::default(),
        }
    }

    /// Set once the FUSE session ends, by an unmount or a failed kernel connection
    #[must_use]
    pub fn ended(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.ended)
    }

    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.view.is_read_only()
    }

    fn handles(&self) -> MutexGuard<'_, Handles> {
        self.handles.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn call<T>(
        &self,
        op: &'static str,
        f: impl FnOnce(&DriveView<S>) -> slashfs_core::Result<T>,
    ) -> Result<T, Errno> {
        f(&self.view).map_err(|err| errno_for(op, &err))
    }

    fn file_attr(&self, attr: Attr) -> FileAttr {
        let (kind, perm, nlink, size) = match attr.kind {
            NodeKind::Dir => (FileType::Directory, 0o755, 2, 4096),
            NodeKind::File => (FileType::RegularFile, 0o644, 1, attr.size),
        };
        FileAttr {
            ino: INodeNo(attr.id),
            size,
            blocks: size.div_ceil(512),
            atime: attr.mtime,
            mtime: attr.mtime,
            ctime: attr.mtime,
            crtime: attr.mtime,
            kind,
            perm,
            nlink,
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: BLOCK_SIZE,
            flags: 0,
        }
    }

    fn attr(&self, op: &'static str, id: NodeId) -> Result<FileAttr, Errno> {
        let attr = self.call(op, |v| v.getattr(id))?;
        Ok(self.file_attr(attr))
    }

    fn child(&self, op: &'static str, dir: NodeId, name: &str) -> Result<Attr, Errno> {
        self.call(op, |v| {
            let id = v.lookup(dir, name)?;
            v.getattr(id)
        })
    }

    fn lookup_entry(&self, parent: NodeId, name: &OsStr) -> Result<FileAttr, Errno> {
        let id = match name.as_encoded_bytes() {
            b"." => parent,
            b".." => self.call("lookup", |v| v.parent(parent))?,
            _ => {
                let name = existing_name(name)?;
                self.call("lookup", |v| v.lookup(parent, name))?
            }
        };
        self.attr("lookup", id)
    }

    fn set_attr(
        &self,
        id: NodeId,
        size: Option<u64>,
        mtime: Option<TimeOrNow>,
    ) -> Result<FileAttr, Errno> {
        let mtime = mtime.map(|t| match t {
            TimeOrNow::SpecificTime(t) => t,
            TimeOrNow::Now => SystemTime::now(),
        });
        if size.is_none() && mtime.is_none() {
            return self.attr("setattr", id);
        }
        let attr = self.call("setattr", |v| v.set_attr(id, size, mtime))?;
        Ok(self.file_attr(attr))
    }

    fn opened(&self, id: NodeId) {
        *self.handles().open.entry(id).or_default() += 1;
    }

    /// One handle on `id` closed. The last one removes the file if it was removed while open
    fn closed(&self, id: NodeId) {
        let hidden = {
            let mut handles = self.handles();
            let Some(count) = handles.open.get_mut(&id) else {
                return;
            };
            *count -= 1;
            if *count > 0 {
                return;
            }
            handles.open.remove(&id);
            handles.hidden.remove(&id)
        };
        if let Some(name) = hidden {
            self.remove_hidden(&name);
        }
    }

    fn remove_hidden(&self, name: &str) {
        let root = self.view.root();
        if let Err(err) = self.view.remove(root, name) {
            tracing::warn!(
                error = err_kind(&err),
                "could not remove a file that was removed while open"
            );
        }
    }

    /// If the file is open, moves it to its hidden name in the root so open handles can still
    /// read it, and returns that name
    fn hide_if_open(
        &self,
        op: &'static str,
        dir: NodeId,
        name: &str,
        id: NodeId,
    ) -> Result<Option<String>, Errno> {
        if !self.handles().open.contains_key(&id) {
            return Ok(None);
        }
        let hidden = format!("{HIDDEN_PREFIX}{id:016x}");
        let root = self.view.root();
        self.call(op, |v| v.rename(dir, name, root, &hidden))?;
        let mut handles = self.handles();
        if handles.open.contains_key(&id) {
            handles.hidden.insert(id, hidden.clone());
            Ok(Some(hidden))
        } else {
            drop(handles);
            self.remove_hidden(&hidden);
            Ok(Some(hidden))
        }
    }

    fn unlink_file(&self, dir: NodeId, name: &OsStr) -> Result<(), Errno> {
        let name = existing_name(name)?;
        let child = self.child("unlink", dir, name)?;
        if child.kind == NodeKind::Dir {
            return Err(Errno::EISDIR);
        }
        if self.view.is_read_only() {
            return Err(Errno::EROFS);
        }
        if self.hide_if_open("unlink", dir, name, child.id)?.is_some() {
            return Ok(());
        }
        self.call("unlink", |v| v.remove(dir, name))
    }

    fn remove_dir(&self, dir: NodeId, name: &OsStr) -> Result<(), Errno> {
        let name = existing_name(name)?;
        let child = self.child("rmdir", dir, name)?;
        if child.kind != NodeKind::Dir {
            return Err(Errno::ENOTDIR);
        }
        self.call("rmdir", |v| v.remove(dir, name))
    }

    fn rename_entry(
        &self,
        from_dir: NodeId,
        from: &OsStr,
        to_dir: NodeId,
        to: &OsStr,
        flags: RenameFlags,
    ) -> Result<(), Errno> {
        if flags.intersects(RenameFlags::RENAME_EXCHANGE | RenameFlags::RENAME_WHITEOUT) {
            return Err(Errno::EINVAL);
        }
        let from = existing_name(from)?;
        let to = new_name(to)?;
        let source = self.child("rename", from_dir, from)?;
        let target = match self.child("rename", to_dir, to) {
            Ok(target) => Some(target),
            Err(e) if e == Errno::ENOENT => None,
            Err(e) => return Err(e),
        };
        let Some(target) = target else {
            return self.call("rename", |v| v.rename(from_dir, from, to_dir, to));
        };
        if flags.contains(RenameFlags::RENAME_NOREPLACE) {
            return Err(Errno::EEXIST);
        }
        if target.id == source.id {
            return Ok(());
        }
        if self.view.is_read_only() {
            return Err(Errno::EROFS);
        }
        let hidden = if target.kind == NodeKind::File && source.kind == NodeKind::File {
            self.hide_if_open("rename", to_dir, to, target.id)?
        } else {
            None
        };
        let renamed = self.call("rename", |v| v.rename(from_dir, from, to_dir, to));
        if renamed.is_err()
            && let Some(hidden) = hidden
        {
            let root = self.view.root();
            if self.view.rename(root, &hidden, to_dir, to).is_ok() {
                self.handles().hidden.remove(&target.id);
            }
        }
        renamed
    }

    fn read_dir(&self, dir: NodeId, offset: u64, reply: &mut ReplyDirectory) -> Result<(), Errno> {
        let parent = self.call("readdir", |v| v.parent(dir))?;
        let listing = self.call("readdir", |v| v.list(dir))?;
        let hidden: Vec<NodeId> = if dir == self.view.root() {
            self.handles().hidden.keys().copied().collect()
        } else {
            Vec::new()
        };
        let dots = [
            (dir, FileType::Directory, OsStr::new(".")),
            (parent, FileType::Directory, OsStr::new("..")),
        ];
        for (i, (id, kind, name)) in (1u64..).zip(dots) {
            if i > offset && reply.add(INodeNo(id), i, kind, name) {
                return Ok(());
            }
        }
        for entry in without_attached_appledouble(listing) {
            let next = entry.attr.id + 2;
            if next <= offset || hidden.contains(&entry.attr.id) {
                continue;
            }
            let kind = match entry.attr.kind {
                NodeKind::Dir => FileType::Directory,
                NodeKind::File => FileType::RegularFile,
            };
            if reply.add(INodeNo(entry.attr.id), next, kind, &entry.name) {
                break;
            }
        }
        Ok(())
    }

    fn open_file(&self, id: NodeId, flags: OpenFlags) -> Result<(), Errno> {
        let attr = self.call("open", |v| v.getattr(id))?;
        if attr.kind == NodeKind::Dir {
            return Err(Errno::EISDIR);
        }
        if flags.acc_mode() != OpenAccMode::O_RDONLY && self.view.is_read_only() {
            return Err(Errno::EROFS);
        }
        self.opened(id);
        Ok(())
    }

    fn create_file(&self, dir: NodeId, name: &OsStr, flags: i32) -> Result<FileAttr, Errno> {
        let name = new_name(name)?;
        let exclusive = flags & libc::O_EXCL != 0;
        let made = self.call("create", |v| v.create_file(dir, name, exclusive))?;
        self.opened(made.id);
        Ok(self.file_attr(made))
    }
}

macro_rules! answer {
    ($reply:expr, $result:expr, |$ok:pat_param| $body:expr) => {
        match $result {
            Ok($ok) => $body,
            Err(errno) => $reply.error(errno),
        }
    };
}

impl<S: Storage + Send + Sync + 'static> Filesystem for DriveFs<S> {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        let _ = config.set_max_write(IO_SIZE);
        let _ = config.set_max_readahead(IO_SIZE);
        if config
            .add_capabilities(InitFlags::FUSE_AUTO_INVAL_DATA)
            .is_err()
        {
            tracing::warn!("this kernel can't drop cached pages of files that change");
        }
        Ok(())
    }

    fn destroy(&mut self) {
        let hidden: Vec<String> = std::mem::take(&mut self.handles().hidden)
            .into_values()
            .collect();
        for name in hidden {
            self.remove_hidden(&name);
        }
        self.ended.store(true, Ordering::SeqCst);
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        answer!(reply, self.lookup_entry(parent.0, name), |attr| reply
            .entry(&TTL, &attr, Generation(0)));
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        answer!(reply, self.attr("getattr", ino.0), |attr| reply
            .attr(&TTL, &attr));
    }

    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        _mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        _fh: Option<FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        answer!(reply, self.set_attr(ino.0, size, mtime), |attr| reply
            .attr(&TTL, &attr));
    }

    fn readlink(&self, _req: &Request, _ino: INodeNo, reply: ReplyData) {
        reply.error(Errno::EINVAL);
    }

    fn mknod(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        mode: u32,
        _umask: u32,
        _rdev: u32,
        _owner: Owner,
        reply: ReplyEntry,
    ) {
        if mode & libc::S_IFMT != libc::S_IFREG {
            reply.error(Errno::EPERM);
            return;
        }
        let made = new_name(name).and_then(|name| {
            let attr = self.call("mknod", |v| v.create_file(parent.0, name, true))?;
            Ok(self.file_attr(attr))
        });
        answer!(reply, made, |attr| reply.entry(&TTL, &attr, Generation(0)));
    }

    fn mkdir(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        _owner: Owner,
        reply: ReplyEntry,
    ) {
        let made = new_name(name).and_then(|name| {
            let attr = self.call("mkdir", |v| v.mkdir(parent.0, name))?;
            Ok(self.file_attr(attr))
        });
        answer!(reply, made, |attr| reply.entry(&TTL, &attr, Generation(0)));
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        answer!(reply, self.unlink_file(parent.0, name), |()| reply.ok());
    }

    fn rmdir(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        answer!(reply, self.remove_dir(parent.0, name), |()| reply.ok());
    }

    fn symlink(
        &self,
        _req: &Request,
        _parent: INodeNo,
        _link_name: &OsStr,
        _target: &std::path::Path,
        _owner: Owner,
        reply: ReplyEntry,
    ) {
        reply.error(Errno::EPERM);
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        let renamed = self.rename_entry(parent.0, name, newparent.0, newname, flags);
        answer!(reply, renamed, |()| reply.ok());
    }

    fn link(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _newparent: INodeNo,
        _newname: &OsStr,
        reply: ReplyEntry,
    ) {
        reply.error(Errno::EPERM);
    }

    fn open(
        &self,
        _req: &Request,
        ino: INodeNo,
        flags: OpenFlags,
        _kill_suid_gid: bool,
        reply: ReplyOpen,
    ) {
        answer!(reply, self.open_file(ino.0, flags), |()| reply
            .opened(FileHandle(0), FopenFlags::empty()));
    }

    fn read(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        let read = self.call("read", |v| v.read(ino.0, offset, size));
        answer!(reply, read, |(data, _eof)| reply.data(&data));
    }

    fn write(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        let written = self.call("write", |v| v.write(ino.0, offset, data));
        let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
        answer!(reply, written, |_| reply.written(len));
    }

    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _lock_owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn release(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        self.closed(ino.0);
        reply.ok();
    }

    fn fsync(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn opendir(&self, _req: &Request, ino: INodeNo, _flags: OpenFlags, reply: ReplyOpen) {
        let opened = self.call("opendir", |v| v.getattr(ino.0)).and_then(|attr| {
            if attr.kind == NodeKind::Dir {
                Ok(())
            } else {
                Err(Errno::ENOTDIR)
            }
        });
        answer!(reply, opened, |()| reply
            .opened(FileHandle(0), FopenFlags::empty()));
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        match self.read_dir(ino.0, offset, &mut reply) {
            Ok(()) => reply.ok(),
            Err(errno) => reply.error(errno),
        }
    }

    fn fsyncdir(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        reply.ok();
    }

    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        const BLOCKS: u64 = (1 << 50) / BLOCK_SIZE as u64;
        let name_len = u32::try_from(MAX_NAME_BYTES).unwrap_or(255);
        reply.statfs(
            BLOCKS, BLOCKS, BLOCKS, 0, 0, BLOCK_SIZE, name_len, BLOCK_SIZE,
        );
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
        flags: i32,
        _kill_suid_gid: bool,
        _owner: Owner,
        reply: ReplyCreate,
    ) {
        answer!(reply, self.create_file(parent.0, name, flags), |attr| {
            reply.created(
                &TTL,
                &attr,
                Generation(0),
                FileHandle(0),
                FopenFlags::empty(),
            );
        });
    }
}

fn existing_name(name: &OsStr) -> Result<&str, Errno> {
    name.to_str().ok_or(Errno::ENOENT)
}

fn new_name(name: &OsStr) -> Result<&str, Errno> {
    name.to_str().ok_or(Errno::EINVAL)
}

/// Maps a view error to an errno, logging failures without the file name
fn errno_for(op: &str, err: &Error) -> Errno {
    match err {
        Error::NotFound(_) => Errno::ENOENT,
        Error::UnknownNode(_) => Errno::ESTALE,
        Error::WrongKind { expected, .. } if *expected == "directory" => Errno::ENOTDIR,
        Error::WrongKind { .. } => Errno::EISDIR,
        Error::Exists(_) => Errno::EEXIST,
        Error::NotEmpty(_) => Errno::ENOTEMPTY,
        Error::InvalidName(_) | Error::InvalidMove => Errno::EINVAL,
        Error::NameTooLong => Errno::ENAMETOOLONG,
        Error::TooLarge => Errno::EFBIG,
        Error::ReadOnly => Errno::EROFS,
        Error::Timeout => {
            tracing::warn!(op, "0G did not answer in time; replying EIO");
            Errno::EIO
        }
        Error::Storage(message) => {
            tracing::warn!(op, error = %message, "0G read failed");
            Errno::EIO
        }
        Error::Decrypt => {
            tracing::error!(op, "a Chunk or Manifest node failed to decrypt");
            Errno::EIO
        }
        Error::WritesStopped => {
            tracing::warn!(op, "the Pending buffer is full and no Commit can free it");
            Errno::EIO
        }
        _ => {
            tracing::error!(op, error = err_kind(err), "view error");
            Errno::EIO
        }
    }
}

fn err_kind(err: &Error) -> &'static str {
    match err {
        Error::NotFound(_) => "not found",
        Error::Manifest(_) => "malformed Manifest node",
        Error::InvalidRef { .. } => "invalid Manifest reference",
        Error::RangeOutOfBounds { .. } => "read past a Chunk list",
        Error::Internal(what) => what,
        _ => "unexpected error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_errors_become_the_errno_a_local_disk_would_give() {
        let cases = [
            (Error::NotFound("a".into()), Errno::ENOENT),
            (Error::UnknownNode(9), Errno::ESTALE),
            (
                Error::WrongKind {
                    expected: "directory",
                    path: "a".into(),
                },
                Errno::ENOTDIR,
            ),
            (
                Error::WrongKind {
                    expected: "file",
                    path: "a".into(),
                },
                Errno::EISDIR,
            ),
            (Error::Exists("a".into()), Errno::EEXIST),
            (Error::NotEmpty("a".into()), Errno::ENOTEMPTY),
            (Error::NameTooLong, Errno::ENAMETOOLONG),
            (Error::TooLarge, Errno::EFBIG),
            (Error::ReadOnly, Errno::EROFS),
            (Error::Timeout, Errno::EIO),
        ];
        for (err, errno) in cases {
            assert_eq!(errno_for("test", &err), errno, "{err:?}");
        }
    }
}
