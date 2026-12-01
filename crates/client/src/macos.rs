mod keychain;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use slashfs_core::Storage;
use slashfs_core::view::{DriveView, ReaderConfig, pending_cap, read_cache_capacity};
use slashfs_nfs::DriveFs;
use slashfs_nfs::mount;

pub use keychain::LegacyKeychain;

use crate::memory::{MemoryPressure, MemoryPressureSignal};
use crate::mount::{
    MountAdapter, MountEnv, MountedAt, MountedDrive, ServedMount, Serving, Timings,
};

const OPEN_FILES_WANTED: libc::rlim_t = 10_240;

/// What a mount needs on macOS, with each view sized for this Mac's RAM. Also raises this
/// process's open-file limit, which a busy mount's connections to 0G come close to
pub fn mount_env() -> Result<MountEnv<NfsMounts>> {
    raise_open_file_limit();
    let ram = total_ram()?;
    Ok(MountEnv {
        adapter: NfsMounts,
        status_dir: status_dir(),
        memory: Arc::new(SysctlMemoryPressure),
        reader: ReaderConfig {
            cache_bytes: read_cache_capacity(ram),
            pending_cap: pending_cap(ram),
            ..ReaderConfig::default()
        },
        timings: Timings::default(),
    })
}

#[must_use]
/// A folder in the user's private temporary folder as macOS names it, whatever `TMPDIR` says, so
/// a process launchd starts answers where a terminal looks
pub fn status_dir() -> PathBuf {
    user_temp_dir().join("slashfs")
}

fn user_temp_dir() -> PathBuf {
    let mut buf = vec![0u8; 1024];
    // SAFETY: `buf` is writable for `buf.len()` bytes, which is the length passed.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if len == 0 || len > buf.len() {
        return std::env::temp_dir();
    }
    buf.truncate(len - 1);
    match String::from_utf8(buf) {
        Ok(dir) => PathBuf::from(dir),
        Err(_) => std::env::temp_dir(),
    }
}

pub fn records_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("slashfs"))
}

pub fn total_ram() -> Result<u64> {
    let mut ram: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: `hw.memsize` is a 64-bit integer, and `ram`/`len` describe a buffer of
    // exactly that size.
    let rc = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&raw mut ram).cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("reading the Mac's RAM size");
    }
    Ok(ram)
}

fn raise_open_file_limit() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid `rlimit` for getrlimit to fill in.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) } != 0 {
        return;
    }
    let wanted = OPEN_FILES_WANTED.min(limit.rlim_max);
    if limit.rlim_cur >= wanted {
        return;
    }
    limit.rlim_cur = wanted;
    // SAFETY: `limit` is a valid `rlimit`, and the soft limit stays under the hard one.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) } != 0 {
        let error = io::Error::last_os_error();
        tracing::warn!(%error, "could not raise the open-file limit");
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SysctlMemoryPressure;

impl MemoryPressureSignal for SysctlMemoryPressure {
    fn level(&self) -> Option<MemoryPressure> {
        let mut level: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>();
        // SAFETY: the sysctl is a C int, and `level`/`len` describe a buffer of exactly that
        // size.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.memorystatus_vm_pressure_level".as_ptr(),
                (&raw mut level).cast(),
                &raw mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0).then(|| pressure_of(level))
    }
}

fn pressure_of(level: libc::c_int) -> MemoryPressure {
    match level {
        ..=1 => MemoryPressure::Normal,
        2 => MemoryPressure::Warn,
        _ => MemoryPressure::Critical,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NfsMounts;

pub struct NfsServed {
    runtime: tokio::runtime::Runtime,
    server: tokio::task::JoinHandle<io::Result<()>>,
    mountpoint: PathBuf,
    source: String,
}

impl std::fmt::Debug for NfsServed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NfsServed")
            .field("mountpoint", &self.mountpoint)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl ServedMount for NfsServed {
    fn check(&mut self) -> Result<Serving> {
        if self.server.is_finished() {
            let why = match self.runtime.block_on(&mut self.server) {
                Ok(Ok(())) => "it stopped".to_string(),
                Ok(Err(e)) => e.to_string(),
                Err(e) => e.to_string(),
            };
            return Ok(Serving::Stopped(why));
        }
        let still = mount::mounted_at(&self.mountpoint).context("reading the mount table")?;
        Ok(match still {
            Some(m) if m.source == self.source => Serving::Mounted,
            _ => Serving::Unmounted,
        })
    }
}

impl MountAdapter for NfsMounts {
    type Served = NfsServed;

    fn serve<S: Storage + Send + Sync + 'static>(
        &self,
        view: Arc<DriveView<S>>,
        tag: &str,
        mountpoint: &Path,
    ) -> Result<NfsServed> {
        let export = mount::export_name(tag);
        let source = mount::source(&export);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .thread_name("slashfs-nfs")
            .enable_all()
            .build()
            .context("starting the NFS server runtime")?;
        let server = runtime.block_on(async {
            let mut listener = NFSTcpListener::bind("127.0.0.1:0", DriveFs::new(view))
                .await
                .context("starting the NFS server")?;
            listener.with_export_name(&export);
            let port = listener.get_listen_port();
            let server = tokio::spawn(async move { listener.handle_forever().await });
            if let Err(e) = mount::mount(&source, port, mountpoint).await {
                server.abort();
                return Err(anyhow::Error::from(e));
            }
            Ok(server)
        })?;
        Ok(NfsServed {
            runtime,
            server,
            mountpoint: mountpoint.to_path_buf(),
            source,
        })
    }

    fn unmount(&self, mountpoint: &Path, force: bool) -> io::Result<()> {
        mount::unmount(mountpoint, force)
    }

    fn drives(&self) -> io::Result<Vec<MountedDrive>> {
        Ok(mount::slashfs_mounts()?
            .into_iter()
            .filter_map(|m| {
                Some(MountedDrive {
                    tag: mount::drive_tag_of(&m.source)?.to_string(),
                    mountpoint: m.mountpoint,
                })
            })
            .collect())
    }

    fn mounted_at(&self, mountpoint: &Path) -> io::Result<Option<MountedAt>> {
        Ok(mount::mounted_at(mountpoint)?.map(|m| MountedAt {
            drive_tag: mount::drive_tag_of(&m.source).map(str::to_string),
            source: m.source,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sysctl_levels_map_to_normal_warn_and_critical() {
        assert_eq!(pressure_of(1), MemoryPressure::Normal);
        assert_eq!(pressure_of(2), MemoryPressure::Warn);
        assert_eq!(pressure_of(4), MemoryPressure::Critical);
    }

    #[test]
    fn this_mac_reports_a_pressure_level() {
        assert!(
            SysctlMemoryPressure.level().is_some(),
            "the sysctl should exist on macOS"
        );
    }

    #[test]
    fn the_status_sockets_are_in_the_users_temp_folder_whatever_tmpdir_says() {
        let output = std::process::Command::new("/usr/bin/getconf")
            .arg("DARWIN_USER_TEMP_DIR")
            .env_remove("TMPDIR")
            .output()
            .unwrap();
        let expected = PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());

        assert_eq!(status_dir(), expected.join("slashfs"));
    }

    #[test]
    fn the_root_file_system_is_not_a_drive() {
        let root = NfsMounts
            .mounted_at(Path::new("/"))
            .expect("read mount table");

        assert_eq!(root.map(|m| m.drive_tag), Some(None));
        assert!(NfsMounts.drives().is_ok());
    }
}
