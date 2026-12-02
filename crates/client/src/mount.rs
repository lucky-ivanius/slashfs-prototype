mod adapter;
mod live;
mod mounts;
mod status;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use slashfs_core::coordinator::DriveAccess;
use slashfs_core::view::{DriveView, ReaderConfig};
use slashfs_core::{CommitConfig, Committer, HeadStore, Status, Storage};

pub use adapter::{MountAdapter, MountedAt, MountedDrive, ServedMount, Serving};
pub use mounts::{MountReport, MountWatch, Mounts};
pub use status::{DriveStatus, LastCommit, MountState};

use crate::drives::{DriveHeads, HeadDirectory, NamedDrive};
use crate::memory::{self, MemoryPressureSignal};
use crate::network::Network;
use crate::records::{self, RecordStore};

const UNANSWERED_LIMIT: u32 = 30;

pub struct MountEnv<A> {
    pub adapter: A,
    pub status_dir: PathBuf,
    pub memory: Arc<dyn MemoryPressureSignal>,
    pub reader: ReaderConfig,
    pub timings: Timings,
}

impl<A> std::fmt::Debug for MountEnv<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountEnv")
            .field("status_dir", &self.status_dir)
            .field("timings", &self.timings)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timings {
    pub mount_poll: Duration,
    pub unmount_patience: Duration,
    pub unmount_retry: Duration,
    pub drain_poll: Duration,
    pub drain_note: Duration,
    pub linger: Duration,
    pub memory_poll: Duration,
    pub commit: CommitConfig,
    pub live_poll: Duration,
    pub live_retry: Duration,
    pub live_max_retry: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            mount_poll: Duration::from_millis(500),
            unmount_patience: Duration::from_secs(3),
            unmount_retry: Duration::from_millis(250),
            drain_poll: Duration::from_millis(250),
            drain_note: Duration::from_secs(10),
            linger: Duration::from_millis(750),
            memory_poll: Duration::from_secs(1),
            commit: CommitConfig::default(),
            live_poll: Duration::from_millis(250),
            live_retry: Duration::from_secs(1),
            live_max_retry: Duration::from_secs(30),
        }
    }
}

#[derive(Clone)]
pub struct MountOptions {
    pub mountpoint: PathBuf,
    /// Reported in the mount's [`DriveStatus`], so `status` and `unmount` show it
    pub network: Option<Network>,
    pub clear_dead_mount: bool,
    pub records: Option<Arc<dyn RecordStore>>,
}

impl MountOptions {
    #[must_use]
    pub fn new(mountpoint: impl Into<PathBuf>) -> Self {
        Self {
            mountpoint: mountpoint.into(),
            network: None,
            clear_dead_mount: false,
            records: None,
        }
    }
}

impl std::fmt::Debug for MountOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountOptions")
            .field("mountpoint", &self.mountpoint)
            .field("network", &self.network)
            .field("clear_dead_mount", &self.clear_dead_mount)
            .field("records", &self.records.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountEvent {
    DeadMountCleared {
        mountpoint: PathBuf,
    },
    Mounted {
        mountpoint: PathBuf,
    },
    Unmounted {
        mountpoint: PathBuf,
    },
    Committing {
        pending_bytes: u64,
        last_error: Option<String>,
    },
    AllCommitted,
    Removed {
        mountpoint: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountPhase {
    Starting,
    Serving,
    Quitting,
    Done,
}

#[derive(Debug, thiserror::Error)]
#[error("Drive {drive:?} is already mounted on this device")]
pub struct AlreadyMounted {
    pub drive: String,
}

#[derive(Debug, thiserror::Error)]
#[error("you were removed from the Workspace of Drive {drive:?}, so it was unmounted")]
pub struct Removed {
    pub drive: String,
}

#[derive(Debug, thiserror::Error)]
#[error("the mount was cancelled before the Drive was mounted")]
pub struct Cancelled;

/// The server stopped while the Drive was mounted. Calls on the mount hang until it is
/// force-unmounted
#[derive(Debug, thiserror::Error)]
#[error("the server of the Drive mounted at {} stopped ({why})", mountpoint.display())]
pub struct ServerStopped {
    pub why: String,
    pub mountpoint: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("{pending_bytes} bytes of saved changes were not Committed ({reason}), so they are lost")]
pub struct ChangesLost {
    pub pending_bytes: u64,
    pub reason: LossReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LossReason {
    Discarded,
    OutOfTime(Option<String>),
}

impl std::fmt::Display for LossReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Discarded => f.write_str("they were discarded"),
            Self::OutOfTime(None) => f.write_str("there was no time left to finish"),
            Self::OutOfTime(Some(e)) => {
                write!(
                    f,
                    "there was no time left to finish; the last try failed: {e}"
                )
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the Drive's server stopped answering")]
pub struct NotAnswering;

#[derive(Debug, thiserror::Error)]
#[error("the server of Drive {drive:?} stopped with {pending_bytes} bytes not Committed")]
pub struct StoppedWithPending {
    pub drive: String,
    pub pending_bytes: u64,
}

type Events = Arc<dyn Fn(MountEvent) + Send + Sync>;

type Unmounter = Box<dyn Fn(&Path, bool) -> io::Result<()> + Send + Sync>;

type ViewStatus = Box<dyn Fn() -> Status + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Control {
    phase: MountPhase,
    mountpoint: Option<PathBuf>,
    cancelled: bool,
    discard: bool,
    deadline: Option<Instant>,
    removed: bool,
}

struct Shared {
    drive: String,
    drive_id: [u8; 32],
    network: Option<Network>,
    read_only: bool,
    unmount: Unmounter,
    control: Mutex<Control>,
    changed: Condvar,
    view: OnceLock<ViewStatus>,
}

impl Shared {
    fn control(&self) -> MutexGuard<'_, Control> {
        lock(&self.control)
    }

    fn update(&self, change: impl FnOnce(&mut Control)) {
        change(&mut self.control());
        self.changed.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let guard = self.control();
        let _ = self.changed.wait_timeout(guard, timeout);
    }

    fn status(&self) -> DriveStatus {
        let view = self.view.get().map(|status| status());
        let control = self.control();
        let state = match control.phase {
            MountPhase::Serving => MountState::Mounted,
            _ => MountState::NotMounted,
        };
        DriveStatus {
            drive: self.drive.clone(),
            drive_id: Some(self.drive_id),
            network: self.network,
            state,
            read_only: self.read_only,
            removed: control.removed,
            pending_bytes: view.as_ref().map_or(0, |s| s.pending_bytes),
            pending: view.as_ref().is_some_and(|s| s.pending),
            committing: view.as_ref().is_some_and(|s| s.committing),
            last_commit: view
                .as_ref()
                .and_then(|s| s.last_commit.as_ref())
                .map(LastCommit::from),
            last_error: view.and_then(|s| s.last_error),
        }
    }
}

#[derive(Clone)]
pub struct MountControl {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for MountControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MountControl")
            .field("drive", &self.shared.drive)
            .field("phase", &self.phase())
            .finish_non_exhaustive()
    }
}

impl MountControl {
    #[must_use]
    pub fn status(&self) -> DriveStatus {
        self.shared.status()
    }

    #[must_use]
    pub fn phase(&self) -> MountPhase {
        self.shared.control().phase
    }

    pub fn cancel(&self) {
        self.shared.update(|c| c.cancelled = true);
    }

    /// Unmounts the Drive, which then Commits what is Pending. A mount still starting is cancelled
    /// instead
    pub fn unmount(&self, force: bool) -> io::Result<()> {
        let (phase, mountpoint) = {
            let control = self.shared.control();
            (control.phase, control.mountpoint.clone())
        };
        match (phase, mountpoint) {
            (MountPhase::Starting, _) => {
                self.cancel();
                Ok(())
            }
            (MountPhase::Serving, Some(mountpoint)) => (self.shared.unmount)(&mountpoint, force),
            _ => Ok(()),
        }
    }

    /// Gives up what is Pending once the Drive is unmounted, instead of waiting for the Commit.
    /// [`MountHandle::wait`] then returns [`ChangesLost`] if anything was left
    pub fn discard(&self) {
        self.shared.update(|c| c.discard = true);
    }

    /// Gives up what is still Pending at `deadline`, as at logout. An earlier deadline already set
    /// stays
    pub fn quit_by(&self, deadline: Instant) {
        self.shared.update(|c| {
            c.deadline = Some(c.deadline.map_or(deadline, |d| d.min(deadline)));
        });
    }
}

#[derive(Debug)]
pub struct MountHandle {
    control: MountControl,
    thread: JoinHandle<Result<()>>,
}

impl MountHandle {
    #[must_use]
    pub fn control(&self) -> MountControl {
        self.control.clone()
    }

    #[must_use]
    pub fn status(&self) -> DriveStatus {
        self.control.status()
    }

    /// Blocks until the mount is over: unmounted, with everything Pending Committed or given up.
    /// [`AlreadyMounted`] and [`Cancelled`] say why nothing was mounted
    pub fn wait(self) -> Result<()> {
        self.thread
            .join()
            .unwrap_or_else(|_| Err(anyhow!("the mount of the Drive panicked")))
    }
}

/// Mounts `drive` on a thread of its own. `events` is called on the mount's threads, and only a
/// failure to start the thread is returned here; the rest comes from [`MountHandle::wait`]
pub fn start<A: MountAdapter, S: Storage + Send + Sync + 'static>(
    env: &Arc<MountEnv<A>>,
    storage: Arc<S>,
    directory: Arc<dyn HeadDirectory>,
    drive: NamedDrive,
    options: MountOptions,
    events: impl Fn(MountEvent) + Send + Sync + 'static,
) -> Result<MountHandle> {
    let unmount = {
        let env = Arc::clone(env);
        move |mountpoint: &Path, force: bool| match env.adapter.unmount(mountpoint, false) {
            Err(_) if force => unmount_patiently(&env, mountpoint, true),
            gentle => gentle,
        }
    };
    let shared = Arc::new(Shared {
        drive: drive.name.clone(),
        drive_id: drive.drive.id,
        network: options.network,
        read_only: drive.access == DriveAccess::ReadOnly,
        unmount: Box::new(unmount),
        control: Mutex::new(Control {
            phase: MountPhase::Starting,
            mountpoint: None,
            cancelled: false,
            discard: false,
            deadline: None,
            removed: false,
        }),
        changed: Condvar::new(),
        view: OnceLock::new(),
    });
    let thread = {
        let (env, shared) = (Arc::clone(env), Arc::clone(&shared));
        let events: Events = Arc::new(events);
        std::thread::Builder::new()
            .name("slashfs-mount".to_string())
            .spawn(move || {
                let mount = Mount {
                    env: &env,
                    drive: &drive,
                    shared: &shared,
                    events: &events,
                };
                let ran = mount.run(storage, directory, options);
                shared.update(|c| c.phase = MountPhase::Done);
                ran
            })
            .context("starting the mount's thread")?
    };
    Ok(MountHandle {
        control: MountControl { shared },
        thread,
    })
}

struct Mount<'a, A> {
    env: &'a MountEnv<A>,
    drive: &'a NamedDrive,
    shared: &'a Arc<Shared>,
    events: &'a Events,
}

impl<A: MountAdapter> Mount<'_, A> {
    fn run<S: Storage + Send + Sync + 'static>(
        &self,
        storage: Arc<S>,
        directory: Arc<dyn HeadDirectory>,
        options: MountOptions,
    ) -> Result<()> {
        let (env, name) = (self.env, &self.drive.name);
        let tag = drive_tag(&self.drive.drive.id);
        let socket = status::socket_path(&env.status_dir, &tag);
        let answering = status::query(&socket)
            .with_context(|| format!("checking whether Drive {name:?} is mounted"))?;
        if answering.is_some() {
            return Err(AlreadyMounted {
                drive: name.clone(),
            }
            .into());
        }
        if options.clear_dead_mount {
            self.clear_dead_mount(&options.mountpoint, &tag)?;
        }
        let mountpoint = prepare_mountpoint(&env.adapter, &options.mountpoint)?;

        let head = directory
            .head(&self.drive.drive.id)
            .with_context(|| format!("reading the Head of Drive {name:?}"))?;
        let mut view = DriveView::new(storage, &self.drive.drive, head, env.reader);
        if self.drive.access == DriveAccess::ReadOnly {
            view = view.read_only();
        }
        let view = Arc::new(view);
        self.shared.view.get_or_init(|| {
            let view = Arc::clone(&view);
            Box::new(move || view.status())
        });
        memory::watch(&view, Arc::clone(&env.memory), env.timings.memory_poll);
        let live = live::Follower::start(
            Arc::clone(&view),
            Arc::clone(&directory),
            self.drive.opener.clone(),
            self.drive.drive.id,
            &env.timings,
            {
                let shared = Arc::clone(self.shared);
                move || shared.update(|c| c.removed = true)
            },
        )?;
        let committer = Committer::start(
            Arc::clone(&view),
            Arc::new(DriveHeads::new(directory, self.drive.opener.clone())) as Arc<dyn HeadStore>,
            env.timings.commit,
        )?;
        let (status_server, mut served) = self.serve(&view, &tag, socket, &mountpoint)?;
        self.shared.update(|c| {
            c.phase = MountPhase::Serving;
            c.mountpoint = Some(mountpoint.clone());
        });
        (self.events)(MountEvent::Mounted {
            mountpoint: mountpoint.clone(),
        });

        let served_ok = self.watch(&mut served, &mountpoint);
        drop(live);
        if served_ok.is_ok() {
            (self.events)(MountEvent::Unmounted {
                mountpoint: mountpoint.clone(),
            });
        }
        self.shared.update(|c| c.phase = MountPhase::Quitting);
        let drained = self.drain(&view, &committer, options.records.as_deref());
        if drained.is_ok() {
            std::thread::sleep(env.timings.linger);
        }
        let outcome = served_ok.and(drained);
        let committer = if outcome.is_ok() {
            Some(committer)
        } else {
            drop(committer);
            None
        };
        drop(served);
        if let Some(committer) = committer {
            committer.stop();
        }
        drop(status_server);
        outcome
    }

    fn clear_dead_mount(&self, mountpoint: &Path, tag: &str) -> Result<()> {
        let wanted = resolve_mountpoint(mountpoint)?;
        let left = self
            .env
            .adapter
            .mounted_at(&wanted)
            .context("reading the mount table")?;
        if left.and_then(|m| m.drive_tag).as_deref() != Some(tag) {
            return Ok(());
        }
        unmount_patiently(self.env, &wanted, true)
            .with_context(|| format!("force-unmounting {}", mountpoint.display()))?;
        (self.events)(MountEvent::DeadMountCleared {
            mountpoint: mountpoint.to_path_buf(),
        });
        Ok(())
    }

    fn serve<S: Storage + Send + Sync + 'static>(
        &self,
        view: &Arc<DriveView<S>>,
        tag: &str,
        socket: PathBuf,
        mountpoint: &Path,
    ) -> Result<(status::StatusServer, A::Served)> {
        if self.shared.control().cancelled {
            return Err(Cancelled.into());
        }
        let status_server = status::serve(socket, {
            let shared = Arc::clone(self.shared);
            move || shared.status()
        })?;
        let served = self
            .env
            .adapter
            .serve(Arc::clone(view), tag, mountpoint)
            .with_context(|| format!("mounting the Drive at {}", mountpoint.display()))?;
        Ok((status_server, served))
    }

    fn watch(&self, served: &mut A::Served, mountpoint: &Path) -> Result<()> {
        loop {
            if self.shared.control().removed {
                return Err(self.removed(mountpoint));
            }
            match served.check()? {
                Serving::Mounted => self.shared.wait(self.env.timings.mount_poll),
                Serving::Unmounted => return Ok(()),
                Serving::Stopped(why) => {
                    return Err(ServerStopped {
                        why,
                        mountpoint: mountpoint.to_path_buf(),
                    }
                    .into());
                }
            }
        }
    }

    fn removed(&self, mountpoint: &Path) -> anyhow::Error {
        if let Err(error) = (self.shared.unmount)(mountpoint, true) {
            tracing::warn!(
                error = %error,
                "could not unmount a Drive the user was removed from"
            );
        }
        self.shared.update(|c| c.discard = true);
        (self.events)(MountEvent::Removed {
            mountpoint: mountpoint.to_path_buf(),
        });
        Removed {
            drive: self.drive.name.clone(),
        }
        .into()
    }

    fn drain<S: Storage + Send + Sync + 'static>(
        &self,
        view: &DriveView<S>,
        committer: &Committer<S>,
        records: Option<&dyn RecordStore>,
    ) -> Result<()> {
        let drive_id = &self.drive.drive.id;
        committer.drain();
        let status = view.status();
        if let Some(records) = records
            && (status.pending || status.committing)
            && let Err(error) = records::note_pending(records, drive_id, status.pending_bytes)
        {
            tracing::warn!(
                error = format!("{error:#}"),
                "could not keep the lost-Pending record; if this quit is cut short, the next \
                 start can't tell what was lost"
            );
        }
        let clear_record = || {
            if let Some(records) = records
                && let Err(error) = records::clear_pending(records, drive_id)
            {
                tracing::warn!(
                    error = format!("{error:#}"),
                    "could not delete the lost-Pending record"
                );
            }
        };
        let mut noted: Option<Instant> = None;
        loop {
            let status = view.status();
            if !status.pending && !status.committing {
                if noted.is_some() {
                    (self.events)(MountEvent::AllCommitted);
                }
                clear_record();
                return Ok(());
            }
            let (discard, deadline) = {
                let control = self.shared.control();
                (control.discard, control.deadline)
            };
            let gave_up = if discard {
                clear_record();
                Some(LossReason::Discarded)
            } else if deadline.is_some_and(|at| Instant::now() >= at) {
                Some(LossReason::OutOfTime(status.last_error.clone()))
            } else {
                None
            };
            if let Some(reason) = gave_up {
                return Err(ChangesLost {
                    pending_bytes: status.pending_bytes,
                    reason,
                }
                .into());
            }
            if noted.is_none_or(|at| at.elapsed() >= self.env.timings.drain_note) {
                (self.events)(MountEvent::Committing {
                    pending_bytes: status.pending_bytes,
                    last_error: status.last_error,
                });
                noted = Some(Instant::now());
            }
            self.shared.wait(self.env.timings.drain_poll);
        }
    }
}

/// A short, non-secret name for a Drive's export and status socket: the first 4 bytes of its
/// Drive ID in hex
#[must_use]
pub fn drive_tag(drive_id: &[u8; 32]) -> String {
    crate::hex(&drive_id[..4])
}

pub fn default_mountpoint(drive: &NamedDrive) -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("slashfs")
        .join(drive_folder(drive)?))
}

/// The folder under `~/slashfs` where `drive` mounts, made of its account, Workspace and Drive
/// IDs. No Drive name is part of it, and an ID that isn't a plain folder name is refused
pub fn drive_folder(drive: &NamedDrive) -> Result<PathBuf> {
    for (what, id) in [
        ("account ID", &drive.account_id),
        ("Workspace ID", &drive.workspace_id),
    ] {
        ensure!(is_folder_id(id), "the {what} {id:?} can't name a folder");
    }
    Ok(Path::new(&drive.account_id)
        .join("workspaces")
        .join(&drive.workspace_id)
        .join(crate::hex(&drive.drive.id)))
}

fn is_folder_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Makes the mountpoint if needed and checks it is an empty folder with nothing mounted on it,
/// a lone `.DS_Store` aside. Returns the path the mount table would list
pub fn prepare_mountpoint<A: MountAdapter>(adapter: &A, path: &Path) -> Result<PathBuf> {
    let wanted = resolve_mountpoint(path)?;
    if let Some(existing) = adapter
        .mounted_at(&wanted)
        .context("reading the mount table")?
    {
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

fn unmount_patiently<A: MountAdapter>(
    env: &MountEnv<A>,
    mountpoint: &Path,
    force: bool,
) -> io::Result<()> {
    let give_up = Instant::now() + env.timings.unmount_patience;
    loop {
        match env.adapter.unmount(mountpoint, force) {
            Ok(()) => return Ok(()),
            Err(e) if Instant::now() >= give_up => return Err(e),
            Err(_) => std::thread::sleep(env.timings.unmount_retry),
        }
    }
}

/// Force-unmounts every slashfs Drive on this device whose server no longer answers, and returns
/// where each was. Drives still served, by any process, are left be
pub fn clear_dead_mounts<A: MountAdapter>(env: &MountEnv<A>) -> Result<Vec<PathBuf>> {
    let mut cleared = Vec::new();
    for drive in mounted_drives(env)? {
        if !matches!(query(env, &drive), Ok(None)) {
            continue;
        }
        match unmount_patiently(env, &drive.mountpoint, true) {
            Ok(()) => cleared.push(drive.mountpoint),
            Err(error) => tracing::warn!(
                drive = drive.tag,
                kind = %error.kind(),
                "a dead mount could not be unmounted"
            ),
        }
    }
    Ok(cleared)
}

pub fn mounted_drives<A: MountAdapter>(env: &MountEnv<A>) -> Result<Vec<MountedDrive>> {
    env.adapter.drives().context("reading the mount table")
}

pub fn find_mounted<A: MountAdapter>(
    env: &MountEnv<A>,
    path: &Path,
) -> Result<Option<MountedDrive>> {
    let wanted = resolve_mountpoint(path)?;
    Ok(mounted_drives(env)?
        .into_iter()
        .find(|m| m.mountpoint == wanted))
}

pub fn query<A>(env: &MountEnv<A>, drive: &MountedDrive) -> Result<Option<DriveStatus>> {
    status::query(&status::socket_path(&env.status_dir, &drive.tag))
}

/// Where `drive_id` is mounted on this device, with the mount's status, if it is
///
/// # Errors
///
/// Fails if the mount table can't be read
pub fn mounted_here<A: MountAdapter>(
    env: &MountEnv<A>,
    drive_id: &[u8; 32],
) -> Result<Option<(MountedDrive, DriveStatus)>> {
    let tag = drive_tag(drive_id);
    for mounted in mounted_drives(env)? {
        if mounted.tag != tag {
            continue;
        }
        if let Ok(Some(status)) = query(env, &mounted)
            && status.drive_id.is_none_or(|id| id == *drive_id)
        {
            return Ok(Some((mounted, status)));
        }
    }
    Ok(None)
}

#[must_use]
pub fn is_mounted_here<A>(env: &MountEnv<A>, drive_id: &[u8; 32]) -> bool {
    let socket = status::socket_path(&env.status_dir, &drive_tag(drive_id));
    matches!(status::query(&socket), Ok(Some(_)))
}

/// Unmounts `drive`, whichever process serves it, and blocks until its server has Committed
/// everything Pending and stopped. `waiting` hears the status while it waits
pub fn unmount<A: MountAdapter>(
    env: &MountEnv<A>,
    drive: &MountedDrive,
    force: bool,
    mut waiting: impl FnMut(&DriveStatus),
) -> Result<()> {
    unmount_patiently(env, &drive.mountpoint, force)
        .with_context(|| format!("unmounting {}", drive.mountpoint.display()))?;
    let socket = status::socket_path(&env.status_dir, &drive.tag);
    let mut last: Option<DriveStatus> = None;
    let mut noted: Option<Instant> = None;
    let mut unanswered = 0;
    loop {
        let status = match status::query(&socket) {
            Ok(None) => break,
            Ok(Some(status)) => status,
            Err(e) => {
                unanswered += 1;
                if unanswered >= UNANSWERED_LIMIT {
                    return Err(e.context(NotAnswering));
                }
                std::thread::sleep(env.timings.drain_poll);
                continue;
            }
        };
        unanswered = 0;
        if status.busy() && noted.is_none_or(|at| at.elapsed() >= env.timings.drain_note) {
            waiting(&status);
            noted = Some(Instant::now());
        }
        last = Some(status);
        std::thread::sleep(env.timings.drain_poll);
    }
    if let Some(status) = last.filter(DriveStatus::busy) {
        return Err(StoppedWithPending {
            drive: status.drive,
            pending_bytes: status.pending_bytes,
        }
        .into());
    }
    Ok(())
}
