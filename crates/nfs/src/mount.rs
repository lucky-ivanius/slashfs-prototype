//! Mounting and unmounting a served Drive with the macOS tools (ADR-0001, SPEC §6).
//!
//! The server exports the Drive as `/slashfs-<id>`, so its mounts are easy to tell apart
//! from other NFS mounts: their source is `localhost:/slashfs-<id>`. Mounts are found with
//! `getfsstat(MNT_NOWAIT)`, which reads the kernel's mount table without touching the
//! mounted Drive. Touching it could block on a dead server (the mount is `hard`) or set
//! off macOS's network-volume prompt.

use std::ffi::CStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;

/// Every export name the server uses starts with this.
pub const EXPORT_PREFIX: &str = "slashfs-";

/// The `mount_nfs` program.
const MOUNT_NFS: &str = "/sbin/mount_nfs";
/// The `umount` program.
const UMOUNT: &str = "/sbin/umount";

/// The export name for a Drive, from a short, non-secret form of its ID.
#[must_use]
pub fn export_name(drive_tag: &str) -> String {
    format!("{EXPORT_PREFIX}{drive_tag}")
}

/// What `mount_nfs` is given as the thing to mount.
#[must_use]
pub fn source(export_name: &str) -> String {
    format!("localhost:/{export_name}")
}

/// The Drive tag a mount's source was made from with [`export_name`] and [`source`], or
/// `None` if it is not a slashfs mount.
#[must_use]
pub fn drive_tag_of(source_name: &str) -> Option<&str> {
    source_name
        .strip_prefix("localhost:/")?
        .strip_prefix(EXPORT_PREFIX)
        .filter(|tag| !tag.is_empty())
}

/// The `mount_nfs -o` options for a server on `port`: SPEC §6's, plus `rdonly` for a
/// `read_only` mount.
///
/// `rsize` is 1 MiB to match the advertised FSINFO read size. `wsize` stays at 256 KiB,
/// since larger writes stall the macOS client when replies are delayed (ADR-0001).
/// `locallocks` because `nfsserve` has no lock manager, and `hard` so a slow reply is
/// waited for rather than failed by the client. A Drive mounted while another Mac holds
/// its Writer Lease is `rdonly` (SPEC §5.6), so macOS refuses writes with `EROFS` at
/// once and Finder shows the Drive as read-only.
#[must_use]
pub fn mount_options(port: u16, read_only: bool) -> String {
    let rdonly = if read_only { ",rdonly" } else { "" };
    format!(
        "vers=3,tcp,port={port},mountport={port},locallocks,\
         rsize=1048576,wsize=262144,hard{rdonly}"
    )
}

/// Mounts `source`, served on `port` of localhost, at `mountpoint`, read-only if
/// `read_only`.
///
/// The server must already be accepting connections: `mount_nfs` talks to it before it
/// returns.
///
/// # Errors
///
/// Returns an error carrying `mount_nfs`'s message if the mount fails.
pub async fn mount(source: &str, port: u16, mountpoint: &Path, read_only: bool) -> io::Result<()> {
    let output = tokio::process::Command::new(MOUNT_NFS)
        .arg("-o")
        .arg(mount_options(port, read_only))
        .arg(source)
        .arg(mountpoint)
        .output()
        .await?;
    check("mount_nfs", &output)
}

/// Unmounts whatever is mounted at `mountpoint`. With `force`, open files on it start
/// failing with `EIO` instead of the unmount failing with "Resource busy".
///
/// # Errors
///
/// Returns an error carrying `umount`'s message if the unmount fails.
pub fn unmount(mountpoint: &Path, force: bool) -> io::Result<()> {
    let mut cmd = std::process::Command::new(UMOUNT);
    if force {
        cmd.arg("-f");
    }
    let output = cmd.arg(mountpoint).output()?;
    check("umount", &output)
}

fn check(program: &str, output: &Output) -> io::Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "{program} failed ({}): {}",
        output.status,
        stderr.trim()
    )))
}

/// A mounted Drive, as the kernel's mount table lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mounted {
    /// What was mounted, `localhost:/slashfs-<id>`.
    pub source: String,
    /// Where it is mounted.
    pub mountpoint: PathBuf,
}

/// Every mount on the system, with its file system type.
fn mount_table() -> io::Result<Vec<(String, Mounted)>> {
    // SAFETY: a null buffer asks only for the number of mounts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
    // Leave room for mounts that appear between the two calls.
    let capacity = count as usize + 8;
    // SAFETY: `statfs` is plain old data, so all-zero is a valid value.
    let mut buf: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; capacity];
    let bytes = libc::c_int::try_from(capacity * std::mem::size_of::<libc::statfs>())
        .map_err(io::Error::other)?;
    // SAFETY: `buf` holds `capacity` entries, and `bytes` says exactly that.
    let filled = unsafe { libc::getfsstat(buf.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
    if filled < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(filled as usize);
    Ok(buf
        .iter()
        .map(|fs| {
            let mounted = Mounted {
                source: c_str(&fs.f_mntfromname),
                mountpoint: PathBuf::from(c_str(&fs.f_mntonname)),
            };
            (c_str(&fs.f_fstypename), mounted)
        })
        .collect())
}

fn c_str(field: &[libc::c_char]) -> String {
    // SAFETY: the kernel NUL-terminates these fixed-size fields. Reinterpreting
    // `c_char` as `u8` is sound as they have the same size.
    let bytes = unsafe { std::slice::from_raw_parts(field.as_ptr().cast::<u8>(), field.len()) };
    CStr::from_bytes_until_nul(bytes)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Every mounted slashfs Drive.
///
/// # Errors
///
/// Returns an error if the mount table cannot be read.
pub fn slashfs_mounts() -> io::Result<Vec<Mounted>> {
    let prefix = source(EXPORT_PREFIX);
    Ok(mount_table()?
        .into_iter()
        .filter(|(fstype, m)| fstype == "nfs" && m.source.starts_with(&prefix))
        .map(|(_, m)| m)
        .collect())
}

/// Whatever is mounted at `mountpoint`, of any file system type, compared as given (so
/// pass the canonical path).
///
/// # Errors
///
/// Returns an error if the mount table cannot be read.
pub fn mounted_at(mountpoint: &Path) -> io::Result<Option<Mounted>> {
    Ok(mount_table()?
        .into_iter()
        .map(|(_, m)| m)
        .find(|m| m.mountpoint == mountpoint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_only_mount_adds_rdonly_to_the_spec_options() {
        let writable: Vec<String> = mount_options(4242, false)
            .split(',')
            .map(String::from)
            .collect();

        let read_only: Vec<String> = mount_options(4242, true)
            .split(',')
            .map(String::from)
            .collect();

        assert_eq!(read_only.last().map(String::as_str), Some("rdonly"));
        assert_eq!(read_only[..read_only.len() - 1], writable[..]);
    }

    #[test]
    fn the_mount_uses_spec_options_and_is_writable() {
        let options = mount_options(4242, false);
        for option in [
            "vers=3",
            "tcp",
            "port=4242",
            "mountport=4242",
            "locallocks",
            "rsize=1048576",
            "wsize=262144",
            "hard",
        ] {
            assert!(options.split(',').any(|o| o == option), "missing {option}");
        }
        assert!(!options.split(',').any(|o| o == "rdonly"));
    }

    #[test]
    fn a_drive_is_mounted_from_its_own_export() {
        assert_eq!(
            source(&export_name("ab12cd34")),
            "localhost:/slashfs-ab12cd34"
        );
    }

    #[test]
    fn a_mounts_source_names_its_drive_tag() {
        assert_eq!(
            drive_tag_of(&source(&export_name("ab12cd34"))),
            Some("ab12cd34")
        );
        assert_eq!(drive_tag_of("localhost:/other"), None);
        assert_eq!(drive_tag_of("localhost:/slashfs-"), None);
    }

    #[test]
    fn the_root_file_system_is_found_in_the_mount_table() {
        let root = mounted_at(Path::new("/")).expect("read mount table");
        assert!(root.is_some());
        assert!(slashfs_mounts().is_ok());
    }
}
