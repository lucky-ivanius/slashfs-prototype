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

const OPEN_FILES_WANTED: libc::rlim_t = 10_240;

const WARN_BELOW_PERCENT: u64 = 15;
const CRITICAL_BELOW_PERCENT: u64 = 5;

/// What a mount needs on Linux, with each view sized for the RAM the sandbox may use. Also
/// raises this process's open-file limit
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

/// Whether `/dev/fuse` is there and opens, so a front end can say what is missing before it
/// signs in. A mount may still be refused for want of permission
pub fn check_fuse() -> Result<(), FuseUnavailable> {
    mount::check_device()
}

const CA_CERTIFICATES: [&str; 7] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/tls/cacert.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
    "/etc/ssl/certs",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this machine has no CA certificates to check TLS connections with")]
pub struct NoCaCertificates;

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

fn has_certificates(place: &Path) -> bool {
    match std::fs::metadata(place) {
        Ok(m) if m.is_file() => m.len() > 0,
        Ok(m) if m.is_dir() => std::fs::read_dir(place).is_ok_and(|mut e| e.next().is_some()),
        _ => false,
    }
}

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

/// The RAM this process may use: the machine's, or its cgroup's limit if that is lower
pub fn total_ram() -> Result<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").context("reading /proc/meminfo")?;
    let machine =
        meminfo_bytes(&meminfo, "MemTotal").context("reading the RAM size from /proc/meminfo")?;
    Ok(Cgroup::own()
        .and_then(|cgroup| cgroup.limit())
        .map_or(machine, |limit| limit.min(machine)))
}

fn meminfo_bytes(meminfo: &str, field: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix(field)?.strip_prefix(':')?;
        let kib: u64 = rest.trim().strip_suffix("kB")?.trim().parse().ok()?;
        kib.checked_mul(1024)
    })
}

struct Cgroup(PathBuf);

impl Cgroup {
    fn own() -> Option<Self> {
        let membership = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        let relative = membership.lines().find_map(|l| l.strip_prefix("0::"))?;
        let dir = Path::new("/sys/fs/cgroup").join(relative.trim_start_matches('/'));
        dir.join("memory.max").exists().then_some(Self(dir))
    }

    fn read(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.0.join(file)).ok()
    }

    fn limit(&self) -> Option<u64> {
        self.read("memory.max")?.trim().parse().ok()
    }

    fn available(&self) -> Option<(u64, u64)> {
        let limit = self.limit()?;
        let current: u64 = self.read("memory.current")?.trim().parse().ok()?;
        let stat = self.read("memory.stat").unwrap_or_default();
        Some((cgroup_available(limit, current, &stat), limit))
    }
}

fn cgroup_available(limit: u64, current: u64, memory_stat: &str) -> u64 {
    let reclaimable = memory_stat
        .lines()
        .find_map(|l| l.strip_prefix("inactive_file ")?.trim().parse::<u64>().ok())
        .unwrap_or(0);
    limit.saturating_sub(current.saturating_sub(reclaimable))
}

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

/// Memory pressure from the memory left, under the cgroup's limit if it has one or else
/// `MemAvailable`. Under 15 % left is WARN, under 5 % CRITICAL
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
pub struct FuseMounts;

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
