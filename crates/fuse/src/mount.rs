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

pub const SOURCE_PREFIX: &str = "slashfs-";

const SUBTYPE: &str = "slashfs";

const FUSE_DEVICE: &str = "/dev/fuse";

const MOUNTINFO: &str = "/proc/self/mountinfo";

const HELPERS: [&str; 2] = ["fusermount3", "fusermount"];

const THREADS: usize = 16;

#[must_use]
pub fn source(drive_tag: &str) -> String {
    format!("{SOURCE_PREFIX}{drive_tag}")
}

#[must_use]
pub fn drive_tag_of(source_name: &str) -> Option<&str> {
    source_name
        .strip_prefix(SOURCE_PREFIX)
        .filter(|tag| !tag.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountEntry {
    pub source: String,
    pub mountpoint: PathBuf,
    pub fs_type: String,
}

impl MountEntry {
    #[must_use]
    pub fn is_drive(&self) -> bool {
        self.fs_type.starts_with("fuse") && drive_tag_of(&self.source).is_some()
    }
}

fn mounts() -> io::Result<Vec<MountEntry>> {
    Ok(parse_mountinfo(&std::fs::read(MOUNTINFO)?))
}

pub fn slashfs_mounts() -> io::Result<Vec<MountEntry>> {
    Ok(mounts()?.into_iter().filter(MountEntry::is_drive).collect())
}

/// Whatever is mounted at `mountpoint`, the top one if several are, compared as given
pub fn mounted_at(mountpoint: &Path) -> io::Result<Option<MountEntry>> {
    Ok(mounts()?
        .into_iter()
        .rev()
        .find(|m| m.mountpoint == mountpoint))
}

fn parse_mountinfo(mountinfo: &[u8]) -> Vec<MountEntry> {
    mountinfo
        .split(|&b| b == b'\n')
        .filter_map(|line| {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    Device,
    DeviceAccess,
    Helper,
    Permission,
}

#[derive(Debug, thiserror::Error)]
#[error("FUSE can't mount here: {missing:?}")]
pub struct FuseUnavailable {
    pub missing: Missing,
    #[source]
    pub source: Option<io::Error>,
}

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error(transparent)]
    Unavailable(FuseUnavailable),
    #[error("mounting with FUSE")]
    Failed(#[source] io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Mounted,
    Unmounted,
    /// The FUSE session ended while still mounted. Calls fail with `ENOTCONN` until a forced
    /// unmount
    Stopped,
}

/// A Drive mounted and served over FUSE. Dropping it unmounts the Drive and ends the session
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
    pub fn state(&self) -> io::Result<State> {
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
        drop(self.session.take());
    }
}

/// Serves `view` at `mountpoint`, with `tag` naming the mount. A read-only view mounts
/// read-only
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

fn mount_error(err: io::Error) -> ServeError {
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

fn refused(err: &io::Error) -> bool {
    if matches!(err.raw_os_error(), Some(libc::EPERM | libc::EACCES)) {
        return true;
    }
    let text = err.to_string();
    err.kind() == io::ErrorKind::PermissionDenied
        || text.contains("no FUSE mount helper found")
        || text.contains("Operation not permitted")
        || text.contains("Permission denied")
}

fn is_root() -> bool {
    // SAFETY: geteuid cannot fail and touches no memory.
    unsafe { libc::geteuid() == 0 }
}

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

/// With `force`, the mount is detached even with files open, and goes once they close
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
