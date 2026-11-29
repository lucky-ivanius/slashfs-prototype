//! The Linux implementations of the platform pieces a mount needs, for the CLI in an
//! Agent's sandbox (SPEC §4.1).
//!
//! - [`FuseMounts`] serves a Drive over FUSE 3 and mounts it, through `slashfs-fuse`. When
//!   the machine lacks something FUSE needs, mounting fails with a [`FuseUnavailable`]
//!   saying what.
//! - [`AvailableMemory`] turns the memory the sandbox has left into a pressure level.
//! - [`mount_env`] puts them together, with the status sockets in the user's runtime folder
//!   and each view sized for the RAM the sandbox may use.
//!
//! There is no secret store: on Linux the Agent token comes from `SLASHFS_AGENT_TOKEN` and
//! stays in RAM ([`crate::agents`]).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use slashfs_core::Storage;
use slashfs_core::view::{DriveView, ReaderConfig, pending_cap, read_cache_capacity};
use slashfs_fuse::mount::{self, ServeError, State};

pub use slashfs_fuse::mount::{FuseUnavailable, Missing};

use crate::memory::{MemoryPressure, MemoryPressureSignal};
use crate::mount::{
    MountAdapter, MountEnv, MountedAt, MountedDrive, ServedMount, Serving, Timings,
};

/// The open files a mount asks for, as on macOS: a busy mount's connections to 0G come
/// close to the usual soft limit of 1,024.
const OPEN_FILES_WANTED: libc::rlim_t = 10_240;

/// Below this share of its RAM left, a sandbox counts as under memory-pressure WARN.
const WARN_BELOW_PERCENT: u64 = 15;
/// Below this share, CRITICAL.
const CRITICAL_BELOW_PERCENT: u64 = 5;

/// What a mount needs on Linux: [`FuseMounts`], [`AvailableMemory`], the status sockets in
/// [`status_dir`], and each view's read cache and Pending cap sized for the RAM the sandbox
/// may use (SPEC §5.4, §5.5). It also raises this process's open-file limit.
///
/// # Errors
///
/// Returns an error if the RAM size can't be read.
pub fn mount_env() -> Result<MountEnv<FuseMounts>> {
    raise_open_file_limit();
    let ram = total_ram()?;
    Ok(MountEnv {
        adapter: FuseMounts,
        status_dir: status_dir(),
        memory: Arc::new(AvailableMemory),
        reader: ReaderConfig {
            cache_bytes: read_cache_capacity(ram),
            pending_cap: pending_cap(ram),
            ..ReaderConfig::default()
        },
        timings: Timings::default(),
    })
}

/// Whether this machine has the FUSE device every mount needs, so a front end can say what
/// is missing before it signs in. A mount may still be refused for want of permission.
///
/// # Errors
///
/// Returns a [`FuseUnavailable`] if `/dev/fuse` is missing or can't be opened.
pub fn check_fuse() -> Result<()> {
    mount::check_device().map_err(Into::into)
}

/// Where Linux distributions keep their CA certificates: the files and folder that
/// `rustls-platform-verifier` reads, through `openssl-probe`, on Linux.
const CA_CERTIFICATES: [&str; 7] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
    "/etc/ssl/certs",
];

/// This machine has no CA certificates, so no TLS connection can be checked: the
/// Coordinator, Clerk and 0G can't be reached. Minimal images such as `debian:slim` have
/// none until the `ca-certificates` package is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this machine has no CA certificates to check TLS connections with")]
pub struct NoCaCertificates;

/// Whether this machine has CA certificates where TLS looks for them, so a front end can say
/// so before any connection fails.
///
/// # Errors
///
/// Returns [`NoCaCertificates`] if it has none.
pub fn check_ca_certificates() -> Result<(), NoCaCertificates> {
    let from_env = ["SSL_CERT_FILE", "SSL_CERT_DIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from);
    let mut places = from_env.chain(CA_CERTIFICATES.iter().map(PathBuf::from));
    if places.any(|place| has_certificates(&place)) {
        Ok(())
    } else {
        Err(NoCaCertificates)
    }
}

/// Whether `place` is a file of certificates or a folder with any in it.
fn has_certificates(place: &Path) -> bool {
    match std::fs::metadata(place) {
        Ok(m) if m.is_file() => m.len() > 0,
        Ok(m) if m.is_dir() => std::fs::read_dir(place).is_ok_and(|mut e| e.next().is_some()),
        _ => false,
    }
}

/// Where the mounts' status sockets go: `$XDG_RUNTIME_DIR/slashfs`, the user's private
/// runtime folder, or `/tmp/slashfs-<uid>` in a sandbox that has none. The mount makes the
/// folder only its user can open.
#[must_use]
pub fn status_dir() -> PathBuf {
    status_dir_in(std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from))
}

fn status_dir_in(runtime_dir: Option<PathBuf>) -> PathBuf {
    match runtime_dir.filter(|dir| dir.is_absolute() && dir.is_dir()) {
        Some(dir) => dir.join("slashfs"),
        None => {
            // SAFETY: getuid cannot fail and touches no memory.
            let uid = unsafe { libc::getuid() };
            std::env::temp_dir().join(format!("slashfs-{uid}"))
        }
    }
}

/// The RAM this process may use: the machine's, or its cgroup's limit if that is lower, as
/// a sandbox's usually is.
///
/// # Errors
///
/// Returns an error if `/proc/meminfo` can't be read.
pub fn total_ram() -> Result<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").context("reading /proc/meminfo")?;
    let machine =
        meminfo_bytes(&meminfo, "MemTotal").context("reading the RAM size from /proc/meminfo")?;
    Ok(Cgroup::own()
        .and_then(|cgroup| cgroup.limit())
        .map_or(machine, |limit| limit.min(machine)))
}

/// The value of `field` in `/proc/meminfo`'s text, in bytes.
fn meminfo_bytes(meminfo: &str, field: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix(field)?.strip_prefix(':')?;
        let kib: u64 = rest.trim().strip_suffix("kB")?.trim().parse().ok()?;
        kib.checked_mul(1024)
    })
}

/// This process's cgroup v2 folder, where its memory limit and use are kept.
struct Cgroup(PathBuf);

impl Cgroup {
    /// The cgroup this process is in, if the machine has cgroup v2.
    fn own() -> Option<Self> {
        let membership = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        let relative = membership.lines().find_map(|l| l.strip_prefix("0::"))?;
        let dir = Path::new("/sys/fs/cgroup").join(relative.trim_start_matches('/'));
        dir.join("memory.max").exists().then_some(Self(dir))
    }

    fn read(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.0.join(file)).ok()
    }

    /// The cgroup's memory limit, or `None` if it has none (`max`).
    fn limit(&self) -> Option<u64> {
        self.read("memory.max")?.trim().parse().ok()
    }

    /// What is left under the limit, and the limit.
    fn available(&self) -> Option<(u64, u64)> {
        let limit = self.limit()?;
        let current: u64 = self.read("memory.current")?.trim().parse().ok()?;
        let stat = self.read("memory.stat").unwrap_or_default();
        Some((cgroup_available(limit, current, &stat), limit))
    }
}

/// What a cgroup with `limit` that uses `current` has left. Its inactive file cache counts
/// as left: the kernel drops it before it runs out.
fn cgroup_available(limit: u64, current: u64, memory_stat: &str) -> u64 {
    let reclaimable = memory_stat
        .lines()
        .find_map(|l| l.strip_prefix("inactive_file ")?.trim().parse::<u64>().ok())
        .unwrap_or(0);
    limit.saturating_sub(current.saturating_sub(reclaimable))
}

/// The memory-pressure level of `available` bytes left of `total`.
fn pressure_of(available: u64, total: u64) -> MemoryPressure {
    if total == 0 {
        return MemoryPressure::Normal;
    }
    let percent = available.saturating_mul(100) / total;
    if percent < CRITICAL_BELOW_PERCENT {
        MemoryPressure::Critical
    } else if percent < WARN_BELOW_PERCENT {
        MemoryPressure::Warn
    } else {
        MemoryPressure::Normal
    }
}

/// Linux has no single pressure level like macOS's, so this reads how much memory is left:
/// under the cgroup's limit if it has one, as a sandbox usually does, or else the machine's
/// `MemAvailable`. Under 15 % left is WARN, and under 5 % CRITICAL.
#[derive(Debug, Clone, Copy, Default)]
pub struct AvailableMemory;

impl MemoryPressureSignal for AvailableMemory {
    fn level(&self) -> Option<MemoryPressure> {
        if let Some((available, limit)) = Cgroup::own().and_then(|c| c.available()) {
            return Some(pressure_of(available, limit));
        }
        let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
        let available = meminfo_bytes(&meminfo, "MemAvailable")?;
        let total = meminfo_bytes(&meminfo, "MemTotal")?;
        Some(pressure_of(available, total))
    }
}

/// Raises the soft limit on open files towards [`OPEN_FILES_WANTED`]. Failing to only risks
/// `EMFILE` later, so it is a warning, not an error.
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

/// Drives served and mounted over FUSE 3.
#[derive(Debug, Clone, Copy, Default)]
pub struct FuseMounts;

/// A Drive [`FuseMounts`] serves. Dropping it unmounts the Drive if it still is, and ends
/// the FUSE session.
#[derive(Debug)]
pub struct FuseServed(mount::Served);

impl ServedMount for FuseServed {
    fn check(&mut self) -> Result<Serving> {
        Ok(match self.0.state().context("reading the mount table")? {
            State::Mounted => Serving::Mounted,
            State::Unmounted => Serving::Unmounted,
            State::Stopped => Serving::Stopped("the FUSE connection closed".to_string()),
        })
    }
}

impl MountAdapter for FuseMounts {
    type Served = FuseServed;

    fn serve<S: Storage + Send + Sync + 'static>(
        &self,
        view: Arc<DriveView<S>>,
        tag: &str,
        mountpoint: &Path,
    ) -> Result<FuseServed> {
        match mount::serve(view, tag, mountpoint) {
            Ok(served) => Ok(FuseServed(served)),
            Err(ServeError::Unavailable(missing)) => Err(missing.into()),
            Err(ServeError::Failed(e)) => Err(anyhow::Error::from(e).context("mounting with FUSE")),
        }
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
            drive_tag: m
                .is_drive()
                .then(|| mount::drive_tag_of(&m.source).map(str::to_string))
                .flatten(),
            source: m.source,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_fields_are_read_in_bytes() {
        let meminfo = "MemTotal:        2048 kB\nMemFree:  10 kB\nMemAvailable:    1024 kB\n";

        assert_eq!(meminfo_bytes(meminfo, "MemTotal"), Some(2048 * 1024));
        assert_eq!(meminfo_bytes(meminfo, "MemAvailable"), Some(1024 * 1024));
        assert_eq!(meminfo_bytes(meminfo, "Mem"), None);
    }

    #[test]
    fn a_cgroup_counts_its_inactive_file_cache_as_left() {
        let stat = "anon 600\nfile 300\ninactive_file 200\nactive_file 100\n";

        assert_eq!(cgroup_available(1000, 900, stat), 300);
        assert_eq!(cgroup_available(1000, 1200, ""), 0);
    }

    #[test]
    fn little_memory_left_is_warn_and_almost_none_is_critical() {
        assert_eq!(pressure_of(50, 100), MemoryPressure::Normal);
        assert_eq!(pressure_of(10, 100), MemoryPressure::Warn);
        assert_eq!(pressure_of(4, 100), MemoryPressure::Critical);
        assert_eq!(pressure_of(0, 0), MemoryPressure::Normal);
    }

    #[test]
    fn the_status_sockets_go_in_the_runtime_folder_or_a_private_one_in_tmp() {
        let runtime = tempfile::tempdir().unwrap();
        assert_eq!(
            status_dir_in(Some(runtime.path().to_path_buf())),
            runtime.path().join("slashfs")
        );

        // SAFETY: getuid cannot fail and touches no memory.
        let uid = unsafe { libc::getuid() };
        let fallback = std::env::temp_dir().join(format!("slashfs-{uid}"));
        assert_eq!(status_dir_in(None), fallback);
        assert_eq!(status_dir_in(Some(PathBuf::from("relative"))), fallback);
    }

    #[test]
    fn an_empty_certificate_file_or_folder_holds_no_certificates() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!has_certificates(dir.path()));
        std::fs::write(dir.path().join("empty.pem"), b"").unwrap();
        assert!(!has_certificates(&dir.path().join("empty.pem")));

        std::fs::write(dir.path().join("ca.pem"), b"-----BEGIN CERTIFICATE-----").unwrap();

        assert!(has_certificates(&dir.path().join("ca.pem")));
        assert!(has_certificates(dir.path()));
        assert!(!has_certificates(&dir.path().join("missing")));
    }

    #[test]
    fn this_machine_reports_its_ram_and_a_pressure_level() {
        assert!(total_ram().unwrap() > 0);
        assert!(AvailableMemory.level().is_some());
    }

    #[test]
    fn the_root_file_system_is_not_a_drive() {
        let root = FuseMounts
            .mounted_at(Path::new("/"))
            .expect("read mount table");

        assert_eq!(root.map(|m| m.drive_tag), Some(None));
        assert!(FuseMounts.drives().is_ok());
    }
}
