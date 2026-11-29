//! Mounting a served Drive with FUSE, finding it in the mount table, and unmounting it.
//!
//! A Drive mounts with the source `slashfs-<tag>`, so its mounts are easy to tell apart from
//! other FUSE mounts. Its type is `fuse.slashfs` through `fusermount3`, and plain `fuse` when
//! root mounts it with mount(2), which leaves the subtype out. Mounts are found in `/proc/self/mountinfo`,
//! which the kernel writes without touching the mounted Drive.
//!
//! As root with `CAP_SYS_ADMIN`, as in most sandboxes, `fuser` mounts with mount(2); any
//! other user mounts through the fuse3 package's `fusermount3`. [`unmount`] does the same:
//! umount2(2), then `fusermount3 -u` if that is not allowed. Before mounting, [`serve`]
//! checks for what FUSE needs and says what is missing as a [`FuseUnavailable`].

use std::ffi::{CString, OsStr, OsString};
use std::fmt;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fuser::{BackgroundSession, Config, MountOption};
use slashfs_core::Storage;
use slashfs_core::view::DriveView;

use crate::DriveFs;

/// Every mount source the adapter uses starts with this.
pub const SOURCE_PREFIX: &str = "slashfs-";

/// The FUSE subtype of every mount, which makes its type `fuse.slashfs` where the mount
/// helper sets it.
pub const SUBTYPE: &str = "slashfs";

/// The kernel's FUSE device.
const FUSE_DEVICE: &str = "/dev/fuse";

/// The mount table of this process's mount namespace.
const MOUNTINFO: &str = "/proc/self/mountinfo";

/// The mount helpers of the fuse3 and fuse packages, in the order they are tried.
const HELPERS: [&str; 2] = ["fusermount3", "fusermount"];

/// How many threads answer the kernel. Each may wait on 0G for up to the view's 4 s
/// deadline, so there are enough for a busy `git` while some of them wait.
const THREADS: usize = 16;

/// The mount source for a Drive, from a short, non-secret form of its ID.
#[must_use]
pub fn source(drive_tag: &str) -> String {
    format!("{SOURCE_PREFIX}{drive_tag}")
}

/// The Drive tag a mount's source was made from with [`source`], or `None` if it is not a
/// slashfs mount.
#[must_use]
pub fn drive_tag_of(source_name: &str) -> Option<&str> {
    source_name
        .strip_prefix(SOURCE_PREFIX)
        .filter(|tag| !tag.is_empty())
}

/// One line of the mount table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    /// What is mounted, as the mount table names it.
    pub source: String,
    /// Where.
    pub mountpoint: PathBuf,
    /// The file system type, such as `fuse.slashfs` or `ext4`.
    pub fs_type: String,
}

impl MountEntry {
    /// Whether this is a slashfs Drive's mount.
    #[must_use]
    pub fn is_drive(&self) -> bool {
        self.fs_type.starts_with("fuse") && drive_tag_of(&self.source).is_some()
    }
}

/// Every mount in this process's mount namespace, in the order they were made.
///
/// # Errors
///
/// Returns an error if the mount table can't be read.
pub fn mounts() -> io::Result<Vec<MountEntry>> {
    Ok(parse_mountinfo(&std::fs::read(MOUNTINFO)?))
}

/// The mounts of slashfs Drives.
///
/// # Errors
///
/// Returns an error if the mount table can't be read.
pub fn slashfs_mounts() -> io::Result<Vec<MountEntry>> {
    Ok(mounts()?.into_iter().filter(MountEntry::is_drive).collect())
}

/// Whatever is mounted at `mountpoint`, on top if several are, compared as given.
///
/// # Errors
///
/// Returns an error if the mount table can't be read.
pub fn mounted_at(mountpoint: &Path) -> io::Result<Option<MountEntry>> {
    Ok(mounts()?
        .into_iter()
        .rev()
        .find(|m| m.mountpoint == mountpoint))
}

/// The mounts listed in `mountinfo`, the text of `/proc/<pid>/mountinfo` (proc(5)).
#[must_use]
pub fn parse_mountinfo(mountinfo: &[u8]) -> Vec<MountEntry> {
    mountinfo
        .split(|&b| b == b'\n')
        .filter_map(|line| {
            // Fields up to the optional ones, then " - ", then the type and the source.
            let at = line.windows(3).position(|w| w == b" - ")?;
            let (head, tail) = (&line[..at], &line[at + 3..]);
            let mountpoint = head.split(|&b| b == b' ').nth(4)?;
            let mut tail = tail.split(|&b| b == b' ');
            let fs_type = tail.next()?;
            let source = tail.next()?;
            Some(MountEntry {
                source: String::from_utf8_lossy(&unescape(source)).into_owned(),
                mountpoint: PathBuf::from(OsString::from_vec(unescape(mountpoint))),
                fs_type: String::from_utf8_lossy(&unescape(fs_type)).into_owned(),
            })
        })
        .collect()
}

/// A mount table field with its `\ooo` octal escapes (of space, tab, newline and `\`) undone.
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        let octal = field
            .get(i + 1..i + 4)
            .filter(|d| field[i] == b'\\' && d.iter().all(|b| (b'0'..=b'7').contains(b)));
        match octal {
            Some(d) => {
                let value = d.iter().fold(0u32, |n, b| n * 8 + u32::from(b - b'0'));
                out.push(u8::try_from(value).unwrap_or(b'?'));
                i += 4;
            }
            None => {
                out.push(field[i]);
                i += 1;
            }
        }
    }
    out
}

/// What a mount needs that this machine is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    /// There is no `/dev/fuse`: the kernel has no FUSE, or a container was started without
    /// the device.
    Device,
    /// `/dev/fuse` is there but can't be opened.
    DeviceAccess,
    /// Not root, and no `fusermount3` to mount with.
    Helper,
    /// The mount was refused: root without `CAP_SYS_ADMIN`, or a security profile that
    /// forbids mounting.
    Permission,
}

/// FUSE can't mount here, for the reason given.
#[derive(Debug)]
pub struct FuseUnavailable {
    /// What is missing.
    pub missing: Missing,
    /// The error that showed it, if there was one.
    pub source: Option<io::Error>,
}

impl fmt::Display for FuseUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.missing {
            Missing::Device => "there is no /dev/fuse",
            Missing::DeviceAccess => "/dev/fuse can't be opened",
            Missing::Helper => "no fusermount3 was found to mount with",
            Missing::Permission => "mounting with FUSE is not permitted",
        };
        f.write_str(what)?;
        if let Some(e) = &self.source {
            write!(f, " ({e})")?;
        }
        Ok(())
    }
}

impl std::error::Error for FuseUnavailable {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_ref().map(|e| e as _)
    }
}

/// Why [`serve`] failed.
#[derive(Debug)]
pub enum ServeError {
    /// FUSE can't mount here.
    Unavailable(FuseUnavailable),
    /// The mount failed for another reason.
    Failed(io::Error),
}

impl fmt::Display for ServeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(e) => e.fmt(f),
            Self::Failed(e) => write!(f, "mounting with FUSE: {e}"),
        }
    }
}

impl std::error::Error for ServeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unavailable(e) => Some(e),
            Self::Failed(e) => Some(e),
        }
    }
}

/// How a served Drive is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Mounted and served.
    Mounted,
    /// Unmounted, by the Client or by the user.
    Unmounted,
    /// The FUSE session ended while the Drive was still mounted. Calls on it fail with
    /// `ENOTCONN` until it is force-unmounted.
    Stopped,
}

/// A Drive mounted and served over FUSE. Dropping it unmounts the Drive, if it still is,
/// and ends the session.
pub struct Served {
    session: Option<BackgroundSession>,
    ended: Arc<AtomicBool>,
    mountpoint: PathBuf,
    source: String,
}

impl fmt::Debug for Served {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Served")
            .field("mountpoint", &self.mountpoint)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl Served {
    /// How the mount is doing now.
    ///
    /// # Errors
    ///
    /// Returns an error if the mount table can't be read.
    pub fn state(&self) -> io::Result<State> {
        // The session is read first: an unmount takes the Drive out of the mount table
        // before the session ends, so a session that ended while the table still lists
        // the Drive really stopped while mounted.
        let ended = self.ended.load(Ordering::SeqCst);
        let listed = mounted_at(&self.mountpoint)?.is_some_and(|m| m.source == self.source);
        Ok(match (listed, ended) {
            (false, _) => State::Unmounted,
            (true, false) => State::Mounted,
            (true, true) => State::Stopped,
        })
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        // An unmounted Drive's session has ended or ends now; one still mounted is
        // unmounted first. Either way this waits a few seconds at most.
        drop(self.session.take());
    }
}

/// Serves `view` over FUSE and mounts it at `mountpoint`, with `tag` naming the mount so it
/// can be found again in the mount table. A read-only view mounts read-only.
///
/// # Errors
///
/// Returns [`ServeError::Unavailable`] if this machine lacks something FUSE needs, and
/// [`ServeError::Failed`] if the mount fails otherwise.
pub fn serve<S: Storage + Send + Sync + 'static>(
    view: Arc<DriveView<S>>,
    tag: &str,
    mountpoint: &Path,
) -> Result<Served, ServeError> {
    check_device().map_err(ServeError::Unavailable)?;
    let fs = DriveFs::new(view);
    let ended = fs.ended();
    let source = source(tag);
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName(source.clone()),
        MountOption::Subtype(SUBTYPE.to_string()),
        MountOption::NoDev,
        MountOption::NoSuid,
        if fs.is_read_only() {
            MountOption::RO
        } else {
            MountOption::RW
        },
    ];
    config.n_threads = Some(THREADS);
    config.clone_fd = true;
    let session = fuser::spawn_mount(fs, mountpoint, &config).map_err(mount_error)?;
    Ok(Served {
        session: Some(session),
        ended,
        mountpoint: mountpoint.to_path_buf(),
        source,
    })
}

/// Whether `/dev/fuse` is there and can be opened, as every FUSE mount needs.
///
/// # Errors
///
/// Returns what is missing if it is not.
pub fn check_device() -> Result<(), FuseUnavailable> {
    let path = Path::new(FUSE_DEVICE);
    if !path.exists() {
        return Err(FuseUnavailable {
            missing: Missing::Device,
            source: None,
        });
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map(drop)
        .map_err(|e| FuseUnavailable {
            missing: Missing::DeviceAccess,
            source: Some(e),
        })
}

/// What a failed mount says about this machine.
fn mount_error(err: io::Error) -> ServeError {
    // `fuser` mounts with mount(2) when it may, and through a helper otherwise.
    if !is_root() && helper().is_none() {
        return ServeError::Unavailable(FuseUnavailable {
            missing: Missing::Helper,
            source: Some(err),
        });
    }
    if refused(&err) {
        return ServeError::Unavailable(FuseUnavailable {
            missing: Missing::Permission,
            source: Some(err),
        });
    }
    ServeError::Failed(err)
}

/// Whether `err`, from mount(2) or `fusermount3`, says mounting is not allowed here.
fn refused(err: &io::Error) -> bool {
    if matches!(err.raw_os_error(), Some(libc::EPERM | libc::EACCES)) {
        return true;
    }
    let text = err.to_string();
    // Root without `CAP_SYS_ADMIN` falls back on a helper: none at all, or one the kernel
    // refuses as well.
    err.kind() == io::ErrorKind::PermissionDenied
        || text.contains("no FUSE mount helper found")
        || text.contains("Operation not permitted")
        || text.contains("Permission denied")
}

fn is_root() -> bool {
    // SAFETY: geteuid cannot fail and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

/// The first of [`HELPERS`] on the `PATH`, or in the usual folders.
fn helper() -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::env::split_paths(&path)
        .chain(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from));
    let dirs: Vec<PathBuf> = dirs.collect();
    HELPERS.iter().find_map(|name| {
        dirs.iter()
            .map(|dir| dir.join(name))
            .find(|candidate| is_executable(candidate))
    })
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Unmounts whatever is mounted at `mountpoint`. With `force`, it is detached even if
/// files are open on it, and the Drive goes once they close or its server ends.
///
/// # Errors
///
/// Returns an error if the unmount fails, for example `EBUSY` because files are open and
/// `force` is off.
pub fn unmount(mountpoint: &Path, force: bool) -> io::Result<()> {
    let path = CString::new(mountpoint.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let flags = if force { libc::MNT_DETACH } else { 0 };
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    if unsafe { libc::umount2(path.as_ptr(), flags) } == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() != Some(libc::EPERM) {
        return Err(err);
    }
    // Not root: the setuid helper unmounts FUSE mounts its user made.
    let helper = helper().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "unmounting as a user other than root needs fusermount3, from the fuse3 package",
        )
    })?;
    let output = Command::new(&helper)
        .arg("-u")
        .args(force.then_some("-z"))
        .arg("--")
        .arg(mountpoint)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(helper_error(
        helper.file_name().unwrap_or(OsStr::new("fusermount3")),
        &String::from_utf8_lossy(&output.stderr),
    ))
}

/// The error a failed `fusermount3 -u` reported on stderr.
fn helper_error(helper: &OsStr, stderr: &str) -> io::Error {
    if stderr.contains("busy") {
        return io::Error::from_raw_os_error(libc::EBUSY);
    }
    if stderr.contains("not found in") || stderr.contains("not mounted") {
        return io::Error::from_raw_os_error(libc::EINVAL);
    }
    io::Error::other(format!("{}: {}", helper.to_string_lossy(), stderr.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTINFO_SAMPLE: &[u8] = b"\
22 1 259:1 / / rw,relatime shared:1 - ext4 /dev/root rw,discard,errors=remount-ro
25 22 0:22 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw
61 22 0:52 / /home/me/slashfs/agent_x/workspaces/org_1/ab12 rw,nosuid,nodev,relatime shared:33 - fuse.slashfs slashfs-ab12cd34 rw,user_id=1000,group_id=1000
62 22 0:53 / /home/me/my\\040drive rw,relatime shared:34 - fuse.sshfs me@host:/srv rw,user_id=1000
";

    #[test]
    fn the_mount_table_lists_each_mount_with_its_source_place_and_type() {
        let mounts = parse_mountinfo(MOUNTINFO_SAMPLE);

        assert_eq!(mounts.len(), 4);
        assert_eq!(
            mounts[2],
            MountEntry {
                source: "slashfs-ab12cd34".to_string(),
                mountpoint: PathBuf::from("/home/me/slashfs/agent_x/workspaces/org_1/ab12"),
                fs_type: "fuse.slashfs".to_string(),
            }
        );
        assert_eq!(mounts[3].mountpoint, PathBuf::from("/home/me/my drive"));
    }

    #[test]
    fn only_slashfs_fuse_mounts_are_drives() {
        let drives: Vec<String> = parse_mountinfo(MOUNTINFO_SAMPLE)
            .into_iter()
            .filter(MountEntry::is_drive)
            .map(|m| m.source)
            .collect();

        assert_eq!(drives, ["slashfs-ab12cd34"]);
        assert_eq!(drive_tag_of("slashfs-ab12cd34"), Some("ab12cd34"));
        assert_eq!(drive_tag_of("slashfs-"), None);
    }

    #[test]
    fn escapes_in_the_mount_table_are_undone() {
        assert_eq!(unescape(br"a\040b\011c\134d\012"), b"a b\tc\\d\n");
        assert_eq!(unescape(br"plain\9"), br"plain\9");
    }

    #[test]
    fn a_busy_drive_the_helper_could_not_unmount_is_ebusy() {
        let err = helper_error(
            OsStr::new("fusermount3"),
            "fusermount3: failed to unmount /m: Device or resource busy\n",
        );

        assert_eq!(err.raw_os_error(), Some(libc::EBUSY));
    }

    #[test]
    fn a_refused_mount_is_told_apart_from_other_failures() {
        assert!(refused(&io::Error::from_raw_os_error(libc::EPERM)));
        assert!(refused(&io::Error::other(
            "fusermount3: mount failed: Operation not permitted"
        )));
        assert!(!refused(&io::Error::from_raw_os_error(libc::ENOTDIR)));
    }
}
