//! `slashfs mount` and `slashfs unmount` (issue #6, ADR-0001).
//!
//! `mount` serves the Drive over loopback NFS and mounts it read-only, then keeps serving
//! in the foreground until the Drive is unmounted, by `slashfs unmount`, `umount`, Finder's
//! eject button, or Ctrl-C here. Drive data stays in RAM: nothing is written to disk
//! except the empty mountpoint folder.
//!
//! The Drive is named: its Head comes from the Relayer and its Drive Key from the
//! Keychain's Master Key (issue #8).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use slashfs_core::Drive;
use slashfs_core::reader::{DriveReader, ReaderConfig, read_cache_capacity};
use slashfs_core::storage::zero_g::ZeroGStorage;
use slashfs_nfs::DriveFs;
use slashfs_nfs::mount::{self, Mounted};

use crate::drives;
use crate::storage_backend::{self, Access, Network};

/// How often `mount` checks whether the Drive is still mounted.
const MOUNT_POLL: Duration = Duration::from_millis(500);

/// How long `unmount` keeps retrying while the Drive is busy. Right after a large read,
/// `umount` was seen failing with "Resource busy" for a moment with no file open, then
/// succeeding.
const UNMOUNT_PATIENCE: Duration = Duration::from_secs(3);

/// Mounts the Drive called `name` as of its Head and serves it until it is unmounted.
/// The Head comes from the Relayer and the Drive Key from the Keychain's Master Key.
///
/// # Errors
///
/// Returns an error if the name is not valid, the mountpoint is not an empty folder or
/// already has something mounted on it, the user is not signed in, has no such Drive or
/// none of its content yet, 0G cannot be reached, `mount_nfs` fails, or the server stops
/// while mounted.
pub fn mount(name: &str, mountpoint: Option<PathBuf>, network: Network) -> Result<()> {
    drives::check_name(name)?;
    // Check the mountpoint first: it needs nothing from the network.
    let mountpoint = match mountpoint {
        Some(path) => path,
        None => default_mountpoint(name)?,
    };
    let mountpoint = prepare_mountpoint(&mountpoint)?;

    let target = drives::open_signed_in(network, name)?;
    let head = drives::seeded_head(&target)?;
    let tag = drive_tag(&target.drive);

    raise_open_file_limit();
    let store = storage_backend::connect(network, Access::Read)?;
    let config = ReaderConfig {
        cache_bytes: read_cache_capacity(total_ram()?),
        ..ReaderConfig::default()
    };
    let reader = Arc::new(DriveReader::new(
        Arc::new(store),
        &target.drive,
        head,
        config,
    ));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the NFS server runtime")?;
    let served = runtime.block_on(serve(Arc::clone(&reader), name, &tag, &mountpoint));
    // Shut the server down before the reader goes: the 0G backend owns a runtime of its
    // own, which must not be dropped from inside this one.
    drop(runtime);
    drop(reader);
    served
}

/// Serves the Drive, mounts it, and waits until it is unmounted. `tag` names its NFS
/// export.
async fn serve(
    reader: Arc<DriveReader<ZeroGStorage>>,
    name: &str,
    tag: &str,
    mountpoint: &Path,
) -> Result<()> {
    let export = mount::export_name(tag);
    let source = mount::source(&export);
    // Loopback only: nothing off this Mac can reach the server, and the firewall does
    // not prompt for it (spike #1).
    let mut listener = NFSTcpListener::bind("127.0.0.1:0", DriveFs::new(reader))
        .await
        .context("starting the NFS server")?;
    listener.with_export_name(&export);
    let port = listener.get_listen_port();
    let mut server = tokio::spawn(async move { listener.handle_forever().await });

    if let Err(e) = mount::mount(&source, port, mountpoint).await {
        server.abort();
        return Err(e).with_context(|| format!("mounting the Drive at {}", mountpoint.display()));
    }
    eprintln!(
        "slashfs: mounted Drive {name:?} read-only at {}. Unmount with `slashfs unmount` or Ctrl-C.",
        mountpoint.display()
    );

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("listening for SIGTERM")?;
    let mut poll = tokio::time::interval(MOUNT_POLL);
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => try_unmount(mountpoint).await,
            _ = sigterm.recv() => try_unmount(mountpoint).await,
            _ = poll.tick() => {
                let still = mount::mounted_at(mountpoint).context("reading the mount table")?;
                if still.is_none_or(|m| m.source != source) {
                    eprintln!("slashfs: Drive {name:?} unmounted from {}", mountpoint.display());
                    return Ok(());
                }
            }
            stopped = &mut server => {
                let why = match stopped {
                    Ok(Ok(())) => "it stopped".to_string(),
                    Ok(Err(e)) => e.to_string(),
                    Err(e) => e.to_string(),
                };
                bail!(
                    "the NFS server failed ({why}); force-unmount {} with `slashfs unmount --force`",
                    mountpoint.display()
                );
            }
        }
    }
}

/// Unmounts on Ctrl-C or SIGTERM. If files are open the unmount fails, so the server
/// keeps serving and the user is told how to finish.
async fn try_unmount(mountpoint: &Path) {
    let path = mountpoint.to_path_buf();
    // `umount` waits on this server, so it must not block the runtime's threads.
    let result = tokio::task::spawn_blocking(move || mount::unmount(&path, false)).await;
    match result {
        Ok(Ok(())) => {} // The next mount-table poll sees it go and returns.
        Ok(Err(e)) => eprintln!(
            "slashfs: could not unmount ({e}). Close files open on the Drive, or run \
             `slashfs unmount --force {}`.",
            mountpoint.display()
        ),
        Err(e) => eprintln!("slashfs: could not unmount: {e}"),
    }
}

/// Unmounts the Drive at `mountpoint`, or every mounted Drive when it is `None`.
///
/// # Errors
///
/// Returns an error if no Drive is mounted there (or at all), or `umount` fails, for
/// example because files are open on the Drive and `force` is off.
pub fn unmount(mountpoint: Option<PathBuf>, force: bool) -> Result<()> {
    let mounted = mount::slashfs_mounts().context("reading the mount table")?;
    let targets: Vec<Mounted> =
        match mountpoint {
            Some(path) => {
                let wanted = resolve_mountpoint(&path)?;
                let found = mounted.into_iter().find(|m| m.mountpoint == wanted);
                vec![found.with_context(|| {
                    format!("no slashfs Drive is mounted at {}", path.display())
                })?]
            }
            None => {
                ensure!(!mounted.is_empty(), "no slashfs Drive is mounted");
                mounted
            }
        };
    for target in targets {
        unmount_patiently(&target.mountpoint, force)
            .with_context(|| format!("unmounting {}", target.mountpoint.display()))?;
        eprintln!("slashfs: unmounted {}", target.mountpoint.display());
    }
    Ok(())
}

/// Unmounts, retrying for up to [`UNMOUNT_PATIENCE`] in case macOS is briefly busy with
/// the Drive. Returns the last failure if it never succeeds.
fn unmount_patiently(mountpoint: &Path, force: bool) -> std::io::Result<()> {
    let give_up = std::time::Instant::now() + UNMOUNT_PATIENCE;
    loop {
        match mount::unmount(mountpoint, force) {
            Ok(()) => return Ok(()),
            Err(e) if std::time::Instant::now() >= give_up => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// A short, non-secret name for a Drive's NFS export: the first 4 bytes of its Drive ID,
/// in hex. The Drive ID is already public in every Pack's 0G tag (SPEC §8), while its name
/// is not.
fn drive_tag(drive: &Drive) -> String {
    drive.id[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// `~/slashfs/<Drive name>`; `/Volumes` would need root (SPEC §10).
fn default_mountpoint(name: &str) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set; pass a mountpoint")?;
    Ok(PathBuf::from(home).join("slashfs").join(name))
}

/// Creates the mountpoint if needed and checks it is an empty folder with nothing
/// mounted on it. A `.DS_Store` alone still counts as empty: Finder leaves one behind
/// when it shows the folder while no Drive is mounted. Returns the canonical path, which
/// the mount table uses.
fn prepare_mountpoint(path: &Path) -> Result<PathBuf> {
    // Check the mount table first: looking inside a mounted Drive could block on it.
    let wanted = resolve_mountpoint(path)?;
    if let Some(existing) = mount::mounted_at(&wanted).context("reading the mount table")? {
        bail!(
            "{} is already mounted at {}",
            existing.source,
            path.display()
        );
    }
    std::fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    let canonical = path
        .canonicalize()
        .with_context(|| format!("resolving {}", path.display()))?;
    let mut entries = std::fs::read_dir(&canonical)
        .with_context(|| format!("reading {}", path.display()))?
        .filter(|e| e.as_ref().map_or(true, |e| e.file_name() != ".DS_Store"));
    ensure!(
        entries.next().is_none(),
        "{} is not empty; mounting over it would hide its files",
        path.display()
    );
    Ok(canonical)
}

/// The path the mount table would list for `path`, without looking inside `path` itself,
/// which may be a mounted Drive. Only its parent is resolved.
fn resolve_mountpoint(path: &Path) -> Result<PathBuf> {
    let absolute =
        std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))?;
    let (Some(parent), Some(name)) = (absolute.parent(), absolute.file_name()) else {
        return Ok(absolute);
    };
    Ok(match parent.canonicalize() {
        Ok(parent) => parent.join(name),
        Err(_) => absolute,
    })
}

/// The most open files macOS lets a process ask for (`OPEN_MAX`).
const OPEN_FILES_WANTED: libc::rlim_t = 10_240;

/// Raises the soft limit on open files. The 0G client keeps a pool of connections per
/// storage node and Pack, and a busy mount was seen holding 189 sockets, close to the
/// 256 that launchd gives apps by default. Failing to raise it only risks `EMFILE` later,
/// so it is a warning, not an error.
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
        eprintln!(
            "slashfs: could not raise the open-file limit: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// The Mac's physical RAM in bytes (`hw.memsize`), which sizes the read cache.
fn total_ram() -> Result<u64> {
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
        return Err(std::io::Error::last_os_error()).context("reading the Mac's RAM size");
    }
    Ok(ram)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_mountpoint_is_created() {
        let parent = tempfile::tempdir().unwrap();
        let wanted = parent.path().join("slashfs").join("Drive");

        let prepared = prepare_mountpoint(&wanted).expect("prepare");

        assert!(wanted.is_dir());
        assert_eq!(prepared, wanted.canonicalize().unwrap());
    }

    #[test]
    fn a_mountpoint_holding_only_a_finder_ds_store_counts_as_empty() {
        // Finder leaves one in ~/slashfs/<name> if it shows the folder while nothing is
        // mounted; that must not block the next mount.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".DS_Store"), b"finder").unwrap();

        assert!(prepare_mountpoint(dir.path()).is_ok());
    }

    #[test]
    fn a_mountpoint_holding_a_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".DS_Store"), b"finder").unwrap();
        std::fs::write(dir.path().join("keep.txt"), b"mine").unwrap();

        let err = prepare_mountpoint(dir.path()).unwrap_err();

        assert!(format!("{err:#}").contains("not empty"), "{err:#}");
    }
}
