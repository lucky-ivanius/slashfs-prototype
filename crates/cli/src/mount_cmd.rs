//! `slashfs mount` and `slashfs unmount` (issues #6 and #9, ADR-0001).
//!
//! `mount` serves the Drive over loopback NFS and mounts it, then keeps serving in the
//! foreground until the Drive is unmounted, by `slashfs unmount`, `umount`, Finder's
//! eject button, or Ctrl-C here. Saves go to the Drive's Pending buffer in RAM, and a
//! [`Committer`] carries them to 0G a few seconds after the last change (SPEC §5.5).
//! Once the Drive is unmounted, `mount` Commits everything still Pending before it
//! exits, and `unmount` waits for that. Drive data stays in RAM: nothing is written to
//! disk except the empty mountpoint folder and the status socket, which holds no data.
//!
//! The Drive is named: its Head comes from the Relayer and its Drive Key from the
//! Keychain's Master Key (issue #8). Each Commit moves the Head through the Relayer.
//!
//! One Mac at a time writes to a Drive: the one holding its Writer Lease (issue #12,
//! SPEC §5.6). `mount` claims the lease first. If another Mac holds it, the Drive mounts
//! read-only, as of the Head it has then. With `--take-over`, `mount` asks that Mac to hand
//! the lease over and waits until it has Committed what it had Pending. While mounted, a
//! [`LeaseKeeper`] renews the lease, and hands it over if another Mac asks; this mount is
//! read-only from then on. Unmounting lets go of the lease.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use slashfs_core::lease::{
    self, LeaseClaim, LeaseConfig, LeaseEvent, LeaseKeeper, LeaseStatus, LeaseStore,
};
use slashfs_core::storage::zero_g::ZeroGStorage;
use slashfs_core::view::{DriveView, ReaderConfig, pending_cap, read_cache_capacity};
use slashfs_core::{CommitConfig, Committer, Drive, HeadStore};
use slashfs_nfs::DriveFs;
use slashfs_nfs::mount::{self, Mounted};

use crate::drives::{self, DriveLease, RelayerDirectory};
use crate::memory_pressure;
use crate::status::{self, Report, human_bytes, human_duration};
use crate::storage_backend::{self, Access, Network};

/// How often `mount` checks whether the Drive is still mounted.
const MOUNT_POLL: Duration = Duration::from_millis(500);

/// How long `unmount` keeps retrying while the Drive is busy. Right after a large read,
/// `umount` was seen failing with "Resource busy" for a moment with no file open, then
/// succeeding.
const UNMOUNT_PATIENCE: Duration = Duration::from_secs(3);

/// How often a mount that is quitting, and `unmount` waiting for it, check on Commits.
const DRAIN_POLL: Duration = Duration::from_millis(250);

/// How often they say what they are still waiting for.
const DRAIN_NOTE: Duration = Duration::from_secs(10);

/// How many status requests in a row may go unanswered before `unmount` stops waiting.
/// Each waits up to 2 s, so this is about a minute.
const UNANSWERED_LIMIT: u32 = 30;

/// Mounts the Drive called `name` as of its Head and serves it until it is unmounted,
/// then Commits whatever is still Pending. The Head comes from the Relayer and the Drive
/// Key from the Keychain's Master Key. A Drive with no Commit yet mounts empty.
///
/// The mount is read-write if this Mac gets the Drive's Writer Lease, and read-only if
/// another Mac holds it. With `take_over`, it waits for that Mac to hand the lease over.
///
/// # Errors
///
/// Returns an error if the name is not valid, the mountpoint is not an empty folder or
/// already has something mounted on it, the Drive is already mounted on this Mac, the
/// user is not signed in or has no such Drive, the Relayer or 0G cannot be reached,
/// `mount_nfs` fails, the server stops while mounted, or changes could not be Committed
/// before quitting.
pub fn mount(
    name: &str,
    mountpoint: Option<PathBuf>,
    network: Network,
    take_over: bool,
) -> Result<()> {
    drives::check_name(name)?;
    // Check the mountpoint first: it needs nothing from the network.
    let mountpoint = match mountpoint {
        Some(path) => path,
        None => default_mountpoint(name)?,
    };
    let mountpoint = prepare_mountpoint(&mountpoint)?;

    let (directory, keys) = drives::signed_in(network)?;
    let target = drives::open(&directory, &keys, name)?;
    let tag = drive_tag(&target.drive);
    // Two mounts of one Drive would be two writers racing for its Head. `serve` checks
    // again, in case one starts in the meantime.
    if let Ok(Some(_)) = status::query(&status::socket_path(&tag)) {
        bail!("Drive {name:?} is already mounted on this Mac; see `slashfs status`");
    }

    raise_open_file_limit();
    let store = storage_backend::connect(network, Access::Write)?;
    let ram = total_ram()?;
    let config = ReaderConfig {
        cache_bytes: read_cache_capacity(ram),
        pending_cap: pending_cap(ram),
        ..ReaderConfig::default()
    };

    // Claimed last before mounting, so the Head it reads is the one the mount starts from.
    let lease = Arc::new(DriveLease::new(Arc::new(directory), target.drive.id));
    let claim = claim_writer_lease(lease.as_ref(), name, take_over)?;
    let writable = matches!(claim.status, LeaseStatus::Held { .. });
    let view = Arc::new(DriveView::new(
        Arc::new(store),
        &target.drive,
        claim.head,
        config,
    ));
    if !writable {
        view.set_read_only();
    }
    memory_pressure::watch(&view);
    let (committer, keeper) = match start_background(&view, &lease, writable, name) {
        Ok(started) => started,
        Err(e) => {
            // Nothing was saved yet, so another Mac may have the Drive at once.
            if writable && let Err(released) = lease.release() {
                drives::warn_lease_kept(name, &released.into());
            }
            return Err(e);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            // Nothing is mounted, so nothing was saved: let another Mac have the Drive.
            drop(committer);
            if let Some(keeper) = keeper
                && let Err(released) = keeper.release()
            {
                drives::warn_lease_kept(name, &released.into());
            }
            return Err(e).context("starting the NFS server runtime");
        }
    };
    let served = runtime.block_on(serve(&view, &committer, name, &tag, &mountpoint, !writable));
    // After a failure, stop the Committer before the runtime goes. A WRITE may be waiting
    // for room in a full Pending buffer; dropping the runtime waits for it, and nothing
    // would ever make room. Stopping fails that write. Dropping the Committer does not
    // wait for a Commit in flight.
    let committer = if served.is_ok() {
        Some(committer)
    } else {
        drop(committer);
        None
    };
    // Shut the server down before the view goes: the 0G backend owns a runtime of its
    // own, which must not be dropped from inside this one.
    drop(runtime);
    if let Some(committer) = committer {
        // Nothing is Pending, so this returns at once.
        committer.stop();
    }
    // Last, once what was saved is Committed (or given up on), so another Mac can write at
    // once. If it fails, the lease expires on its own.
    if let Some(keeper) = keeper
        && let Err(e) = keeper.release()
    {
        drives::warn_lease_kept(name, &e.into());
    }
    drop(view);
    served
}

/// Starts Committing the mount's changes and, if it holds the Writer Lease, renewing the
/// lease.
fn start_background(
    view: &Arc<DriveView<ZeroGStorage>>,
    lease: &Arc<DriveLease<RelayerDirectory>>,
    writable: bool,
    name: &str,
) -> Result<(Committer<ZeroGStorage>, Option<LeaseKeeper>)> {
    let committer = Committer::start(
        Arc::clone(view),
        Arc::clone(lease) as Arc<dyn HeadStore>,
        CommitConfig::default(),
    )?;
    if !writable {
        return Ok((committer, None));
    }
    let keeper = LeaseKeeper::start(
        Arc::clone(view),
        Arc::clone(lease) as Arc<dyn LeaseStore>,
        LeaseConfig::default(),
        report_lease(name),
    )?;
    Ok((committer, Some(keeper)))
}

/// Claims the Writer Lease of Drive `name` for this mount, waiting for the Mac that holds
/// it to hand it over if `take_over`, and tells the user what came of it.
///
/// # Errors
///
/// Returns an error if the Relayer could not be asked.
fn claim_writer_lease(lease: &dyn LeaseStore, name: &str, take_over: bool) -> Result<LeaseClaim> {
    let claim = lease::acquire(lease, take_over, &LeaseConfig::default(), |expires_in| {
        eprintln!(
            "slashfs: asked the Mac writing to Drive {name:?} to hand it over. It Commits what \
             it has Pending first, which can take a minute. If that Mac has stopped, its \
             Writer Lease runs out in {}. Press Ctrl-C to stop waiting.",
            human_duration(expires_in)
        );
    })
    .with_context(|| format!("claiming the Writer Lease of Drive {name:?}"))?;
    match claim.status {
        LeaseStatus::Held { .. } if take_over => {
            eprintln!("slashfs: this Mac holds the Writer Lease of Drive {name:?} now.");
        }
        LeaseStatus::Elsewhere { expires_in } => eprintln!(
            "slashfs: Drive {name:?} is open for writing on another Mac, so it mounts \
             read-only here, as it is now. To write here, unmount it and run `slashfs mount \
             --take-over {}`. If the other mount stopped without unmounting, its Writer Lease \
             runs out in {}.",
            drives::shell_word(name),
            human_duration(expires_in)
        ),
        _ => {}
    }
    Ok(claim)
}

/// Tells the user what happens to the Writer Lease of Drive `name` while it is mounted.
fn report_lease(name: &str) -> impl Fn(LeaseEvent) + Send + 'static {
    let name = name.to_string();
    move |event| match event {
        LeaseEvent::HandingOver => eprintln!(
            "slashfs: another Mac is taking Drive {name:?} over. This mount is read-only from \
             now on; Committing what is Pending first..."
        ),
        LeaseEvent::HandedOver => eprintln!(
            "slashfs: everything saved here is Committed, and the other Mac writes to Drive \
             {name:?} now. This mount stays read-only; unmount it when you are done."
        ),
        LeaseEvent::Lost => eprintln!(
            "slashfs: another Mac took Drive {name:?} over while this one could not renew its \
             Writer Lease, so this mount is read-only now. What is still Pending here can't be \
             Committed."
        ),
        LeaseEvent::RenewFailed(why) => eprintln!(
            "slashfs: could not renew the Writer Lease of Drive {name:?} ({why}); trying again \
             in {}.",
            human_duration(LeaseConfig::default().renew_every)
        ),
        _ => {}
    }
}

/// Serves the Drive, mounts it (read-only if `read_only`), and waits until it is
/// unmounted, then until nothing is Pending. `tag` names its NFS export and its status
/// socket.
async fn serve(
    view: &Arc<DriveView<ZeroGStorage>>,
    committer: &Committer<ZeroGStorage>,
    name: &str,
    tag: &str,
    mountpoint: &Path,
    read_only: bool,
) -> Result<()> {
    let export = mount::export_name(tag);
    let source = mount::source(&export);
    let _status = status::serve(status::socket_path(tag), {
        let view = Arc::clone(view);
        let name = name.to_string();
        move || Report::new(&name, &view.status())
    })?;
    // Loopback only: nothing off this Mac can reach the server, and the firewall does
    // not prompt for it (spike #1).
    let mut listener = NFSTcpListener::bind("127.0.0.1:0", DriveFs::new(Arc::clone(view)))
        .await
        .context("starting the NFS server")?;
    listener.with_export_name(&export);
    let port = listener.get_listen_port();
    let mut server = tokio::spawn(async move { listener.handle_forever().await });

    if let Err(e) = mount::mount(&source, port, mountpoint, read_only).await {
        server.abort();
        return Err(e).with_context(|| format!("mounting the Drive at {}", mountpoint.display()));
    }
    if read_only {
        eprintln!(
            "slashfs: mounted Drive {name:?} read-only at {}. Unmount with `slashfs unmount` \
             or Ctrl-C.",
            mountpoint.display()
        );
    } else {
        eprintln!(
            "slashfs: mounted Drive {name:?} at {}. Saved files are Committed to 0G a few \
             seconds after the last change. Unmount with `slashfs unmount` or Ctrl-C.",
            mountpoint.display()
        );
    }

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .context("listening for SIGTERM")?;
    let mut poll = tokio::time::interval(MOUNT_POLL);
    let served = loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => try_unmount(mountpoint).await,
            _ = sigterm.recv() => try_unmount(mountpoint).await,
            _ = poll.tick() => {
                let still = mount::mounted_at(mountpoint).context("reading the mount table")?;
                if still.is_none_or(|m| m.source != source) {
                    eprintln!("slashfs: Drive {name:?} unmounted from {}", mountpoint.display());
                    break Ok(());
                }
            }
            stopped = &mut server => {
                let why = match stopped {
                    Ok(Ok(())) => "it stopped".to_string(),
                    Ok(Err(e)) => e.to_string(),
                    Err(e) => e.to_string(),
                };
                break Err(anyhow::anyhow!(
                    "the NFS server failed ({why}); force-unmount {} with `slashfs unmount --force`",
                    mountpoint.display()
                ));
            }
        }
    };
    // Whatever stopped the mount, what was saved still goes to 0G.
    let drained = drain(view, committer).await;
    if drained.is_ok() {
        // Keep answering a little longer, so a waiting `slashfs unmount` sees that
        // nothing is Pending before the status socket goes.
        tokio::time::sleep(DRAIN_POLL * 3).await;
    }
    served.and(drained)
}

/// Commits everything still Pending, and waits for it (SPEC §5.5: unmount and quit wait
/// until nothing is Pending). Ctrl-C gives up, losing what is Pending.
async fn drain(view: &DriveView<ZeroGStorage>, committer: &Committer<ZeroGStorage>) -> Result<()> {
    committer.drain();
    let mut poll = tokio::time::interval(DRAIN_POLL);
    let mut noted: Option<Instant> = None;
    loop {
        let status = view.status();
        if !status.pending && !status.committing {
            if noted.is_some() {
                eprintln!("slashfs: everything saved is Committed.");
            }
            return Ok(());
        }
        let at_risk = human_bytes(status.pending_bytes);
        if status.blocked {
            let why = status
                .last_error
                .unwrap_or_else(|| "another Commit moved the Drive's Head".to_string());
            bail!("{at_risk} of saved changes could not be Committed ({why}), so they are lost");
        }
        if noted.is_none_or(|at| at.elapsed() >= DRAIN_NOTE) {
            let why = status
                .last_error
                .map(|e| format!(" The last try failed ({e}); trying again."))
                .unwrap_or_default();
            eprintln!(
                "slashfs: Committing {at_risk} still Pending before quitting. Press Ctrl-C to \
                 quit without it.{why}"
            );
            noted = Some(Instant::now());
        }
        tokio::select! {
            _ = poll.tick() => {}
            _ = tokio::signal::ctrl_c() => {
                bail!("quit with {at_risk} of saved changes not Committed; they are lost");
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
        wait_for_commits(&target)?;
        eprintln!("slashfs: unmounted {}", target.mountpoint.display());
    }
    Ok(())
}

/// Waits until the server of a Drive just unmounted has Committed everything Pending and
/// stopped. It stops answering on its status socket once it has.
///
/// # Errors
///
/// Returns an error if the server stopped with changes still Pending.
fn wait_for_commits(target: &Mounted) -> Result<()> {
    let Some(tag) = mount::drive_tag_of(&target.source) else {
        return Ok(());
    };
    let socket = status::socket_path(tag);
    let mut last: Option<Report> = None;
    let mut noted: Option<Instant> = None;
    let mut unanswered = 0;
    loop {
        let report = match status::query(&socket) {
            // The server has stopped and taken its socket with it.
            Ok(None) => break,
            Ok(Some(report)) => report,
            // A server busy enough not to answer in time is still there, but one that
            // never answers again has hung.
            Err(e) => {
                unanswered += 1;
                if unanswered >= UNANSWERED_LIMIT {
                    return Err(e.context(
                        "the Drive's server stopped answering; run `slashfs status` to see \
                         whether it is still Committing",
                    ));
                }
                std::thread::sleep(DRAIN_POLL);
                continue;
            }
        };
        unanswered = 0;
        if report.busy() && noted.is_none_or(|at| at.elapsed() >= DRAIN_NOTE) {
            eprintln!(
                "slashfs: waiting for {} still Pending on Drive {:?} to be Committed...",
                human_bytes(report.pending_bytes),
                report.drive
            );
            noted = Some(Instant::now());
        }
        last = Some(report);
        std::thread::sleep(DRAIN_POLL);
    }
    if let Some(report) = last.filter(Report::busy) {
        bail!(
            "the server of Drive {:?} stopped with {} not Committed",
            report.drive,
            human_bytes(report.pending_bytes)
        );
    }
    Ok(())
}

/// Shows, for every mounted Drive, how much is Pending and when it last Committed. Needs
/// no sign-in: it asks the mounts on this Mac.
///
/// # Errors
///
/// Returns an error if the mount table cannot be read.
pub fn status() -> Result<()> {
    let mounted = mount::slashfs_mounts().context("reading the mount table")?;
    if mounted.is_empty() {
        println!("No slashfs Drive is mounted.");
        return Ok(());
    }
    let now = SystemTime::now();
    for target in mounted {
        let report =
            mount::drive_tag_of(&target.source).map(|tag| status::query(&status::socket_path(tag)));
        match report {
            Some(Ok(Some(report))) => print!("{}", report.describe(&target.mountpoint, now)),
            _ => println!(
                "A Drive at {} is mounted, but its server is not answering. If it stopped, \
                 unmount it with `slashfs unmount --force {}`.",
                target.mountpoint.display(),
                target.mountpoint.display()
            ),
        }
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
