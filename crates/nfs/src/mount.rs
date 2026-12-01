use std::ffi::CStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;

pub const EXPORT_PREFIX: &str = "slashfs-";

const MOUNT_NFS: &str = "/sbin/mount_nfs";
const UMOUNT: &str = "/sbin/umount";

#[must_use]
pub fn export_name(drive_tag: &str) -> String {
    format!("{EXPORT_PREFIX}{drive_tag}")
}

#[must_use]
pub fn source(export_name: &str) -> String {
    format!("localhost:/{export_name}")
}

#[must_use]
pub fn drive_tag_of(source_name: &str) -> Option<&str> {
    source_name
        .strip_prefix("localhost:/")?
        .strip_prefix(EXPORT_PREFIX)
        .filter(|tag| !tag.is_empty())
}

#[must_use]
pub fn mount_options(port: u16) -> String {
    format!(
        "vers=3,tcp,port={port},mountport={port},locallocks,\
         rsize=1048576,wsize=262144,hard,actimeo=1"
    )
}

/// Mounts `source` at `mountpoint`. The server on `port` must already accept connections
pub async fn mount(source: &str, port: u16, mountpoint: &Path) -> io::Result<()> {
    let output = tokio::process::Command::new(MOUNT_NFS)
        .arg("-o")
        .arg(mount_options(port))
        .arg(source)
        .arg(mountpoint)
        .output()
        .await?;
    check("mount_nfs", &output)
}

/// With `force`, open files on the mount start failing with `EIO` instead of the unmount
/// failing as busy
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mounted {
    pub source: String,
    pub mountpoint: PathBuf,
}

fn mount_table() -> io::Result<Vec<(String, Mounted)>> {
    // SAFETY: a null buffer asks only for the number of mounts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count < 0 {
        return Err(io::Error::last_os_error());
    }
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

/// Every mounted slashfs Drive, read from the kernel's mount table without touching the
/// Drives, so a dead server can't block it
pub fn slashfs_mounts() -> io::Result<Vec<Mounted>> {
    let prefix = source(EXPORT_PREFIX);
    Ok(mount_table()?
        .into_iter()
        .filter(|(fstype, m)| fstype == "nfs" && m.source.starts_with(&prefix))
        .map(|(_, m)| m)
        .collect())
}

/// Whatever is mounted at `mountpoint`, compared as given, so pass the canonical path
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
    fn the_mount_uses_spec_options_and_is_writable() {
        let options = mount_options(4242);
        for option in [
            "vers=3",
            "tcp",
            "port=4242",
            "mountport=4242",
            "locallocks",
            "rsize=1048576",
            "wsize=262144",
            "hard",
            "actimeo=1",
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
