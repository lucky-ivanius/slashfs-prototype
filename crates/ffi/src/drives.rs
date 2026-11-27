//! The user's Drives and their mounts, for the app's menu (SPEC §5.8).
//!
//! [`Client::drives`] lists every Drive on the account. [`Client::mount`] and
//! [`Client::unmount`] mount a Drive in its folder under `~/slashfs` and unmount it, by Drive ID, which
//! is how the app remembers them. [`Client::watch_mounts`] tells a [`MountListener`] about
//! every mount whenever one changes, and [`Client::unmount_all`] unmounts them all and
//! waits until what they had Pending is Committed, as Quit does, or until
//! [`Client::discard_pending`] gives up on it ("Quit Anyway").
//!
//! Several Macs may mount and write to one Drive at once: a Commit that finds the Head moved
//! is merged with the other writer's, path by path (SPEC §5.6).
//!
//! Setting up: [`Client::create_drive`] makes a Drive, and the first time also the Master
//! Key, showing nothing; [`Client::recover`] puts the Master Key on this Mac from the
//! Recovery Key, as the 24 words or the code. "Show Recovery Key" reads it with
//! [`Client::recovery_key`], and [`Client::mark_recovery_key_copied`] records that the user
//! copied it, which ends the reminder [`Client::reminds_of_recovery_key`] asks about
//! (ADR-0019). The first mount on this Mac records its device ID, which ends the reminder
//! once a second Mac does the same.
//!
//! Restarts (SPEC §5.7): [`Client::clear_dead_mounts`] force-unmounts what a crash
//! left on a dead server, and each mount clears its own as well. While a mount quits with
//! something Pending, it keeps the lost-Pending record in
//! `~/Library/Application Support/slashfs`, and [`Client::take_lost_pending`] reads it at
//! the next start. At logout, [`Client::give_up_pending_after`] sets how long the Drives
//! have left to upload.
//!
//! The Coordinator and 0G are connected at the first call that needs them, once the user is
//! signed in, and kept until Sign Out.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context;
use slashfs_client::devices;
use slashfs_client::drives::{self, CoordinatorDirectory, DriveDirectory, NamedDrive};
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{self, MountEnv, MountOptions, MountPhase, MountWatch, Mounts};
use slashfs_client::network::Access;
use slashfs_client::records::{self, RecordStore};
use slashfs_client::recovery;
use slashfs_client::sign_in::ClerkApp;
use slashfs_client::{Network, SecretStore};
use slashfs_core::storage::zero_g::ZeroGStorage;

use crate::workspaces::{InvitationInfo, WorkspaceInfo};
use crate::{Client, ClientError, on_thread};

/// How often the mounts are checked for changes to tell the [`MountListener`].
const WATCH_EVERY: Duration = Duration::from_millis(500);

/// The platform's mount adapter: loopback NFS on macOS (ADR-0001).
#[cfg(target_os = "macos")]
pub(crate) type Adapter = slashfs_client::macos::NfsMounts;

/// Other platforms have no mount adapter yet. [`mount_env`] fails there, so none is ever
/// made; the type only lets the crate build.
#[cfg(not(target_os = "macos"))]
pub(crate) type Adapter = Arc<slashfs_client::testing::FakeMounts>;

#[cfg(target_os = "macos")]
pub(crate) fn mount_env() -> anyhow::Result<MountEnv<Adapter>> {
    slashfs_client::macos::mount_env()
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn mount_env() -> anyhow::Result<MountEnv<Adapter>> {
    Err(anyhow::anyhow!("this platform has no mount adapter yet"))
}

/// Where the lost-Pending records go: `~/Library/Application Support/slashfs` on macOS.
#[cfg(target_os = "macos")]
fn record_store() -> anyhow::Result<Arc<dyn RecordStore>> {
    Ok(Arc::new(records::DirRecords::new(
        slashfs_client::macos::records_dir()?,
    )))
}

#[cfg(not(target_os = "macos"))]
fn record_store() -> anyhow::Result<Arc<dyn RecordStore>> {
    Err(anyhow::anyhow!("this platform has no record store yet"))
}

/// One of the user's Drives.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DriveInfo {
    /// The Drive's ID, in lowercase hex. It is public (SPEC §8), so the app may keep it.
    pub id: String,
    /// The Drive's name. It is private: the app shows it but keeps it nowhere.
    pub name: String,
    /// The ID of the Workspace it belongs to, one of [`DriveList::workspaces`].
    pub workspace_id: String,
}

/// The user's Drives as this Mac sees them.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DriveList {
    /// The Drives this Mac's Master Key opens.
    pub drives: Vec<DriveInfo>,
    /// How many of the account's Drives it does not open. A Mac with no Master Key opens
    /// none, and needs the Recovery Key.
    pub unopened: u32,
    /// The Workspaces this Mac opens, the personal one first. The menu groups the Drives by
    /// them once there is a shared one.
    pub workspaces: Vec<WorkspaceInfo>,
    /// Whether the account may make shared Workspaces. The alpha turns this off.
    pub can_create_workspaces: bool,
    /// The invitations to shared Workspaces waiting for the user, oldest first. Nothing of
    /// a Workspace but its name shows before the user accepts.
    pub invitations: Vec<InvitationInfo>,
    /// The shared Workspaces the account joined whose Drives this Mac can't open until an
    /// Admin's slashfs lets it in.
    pub joining: Vec<WorkspaceInfo>,
}

/// The Recovery Key: the Master Key as 24 words and as a code, which both stand for the
/// same key (ADR-0019). Its `Debug` output leaves the key out.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct RecoveryKey {
    /// The 24 words, in order.
    pub words: Vec<String>,
    /// The code, in groups of 4 characters separated by dashes.
    pub code: String,
}

impl std::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecoveryKey(..)")
    }
}

impl From<recovery::RecoveryKey> for RecoveryKey {
    fn from(key: recovery::RecoveryKey) -> Self {
        Self {
            words: key.words().to_vec(),
            code: key.code().to_string(),
        }
    }
}

impl From<drives::DriveList> for DriveList {
    fn from(list: drives::DriveList) -> Self {
        Self {
            drives: list.drives.iter().map(DriveInfo::from).collect(),
            unopened: u32::try_from(list.unopened).unwrap_or(u32::MAX),
            workspaces: list
                .workspaces
                .into_iter()
                .map(WorkspaceInfo::from)
                .collect(),
            can_create_workspaces: list.can_create_workspaces,
            invitations: list
                .invitations
                .into_iter()
                .map(InvitationInfo::from)
                .collect(),
            joining: list.joining.into_iter().map(WorkspaceInfo::from).collect(),
        }
    }
}

impl From<&drives::NamedDrive> for DriveInfo {
    fn from(drive: &drives::NamedDrive) -> Self {
        Self {
            id: hex(&drive.drive.id),
            name: drive.name.clone(),
            workspace_id: drive.workspace_id.clone(),
        }
    }
}

/// Where a mount is in its life.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum MountState {
    /// Reading the Drive's Head and mounting.
    Mounting,
    /// Mounted, and changes are Committed.
    Mounted,
    /// Unmounted, and Committing what is still Pending.
    Unmounting,
    /// Over, after an unmount by the app or by the user, as with Eject in Finder.
    Unmounted,
    /// Over, because the mount failed.
    Failed {
        /// Why, in English, for diagnosis.
        detail: String,
    },
    /// Over, because the account was removed from the Drive's Workspace: the Drive was
    /// unmounted, what wasn't uploaded is lost, and the Mac forgot its keys (ADR-0017).
    Removed,
}

/// One mount of a Drive.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MountReport {
    /// The Drive's ID, in lowercase hex.
    pub drive_id: String,
    /// Where the Drive is mounted, or was to be.
    pub mountpoint: String,
    /// Where the mount is in its life.
    pub state: MountState,
    /// The Pending bytes of file content: what is not yet uploaded.
    pub pending_bytes: u64,
    /// Whether anything is not yet Committed: Pending, file content or not, or a Commit
    /// running.
    pub pending: bool,
    /// When the latest Commit of this mount landed, if one has.
    pub last_commit_at: Option<SystemTime>,
}

impl From<mount::MountReport> for MountReport {
    fn from(report: mount::MountReport) -> Self {
        let state = match (report.phase, report.failure) {
            (MountPhase::Done, _) if report.status.removed => MountState::Removed,
            (MountPhase::Starting, _) => MountState::Mounting,
            (MountPhase::Serving, _) => MountState::Mounted,
            (MountPhase::Quitting, _) => MountState::Unmounting,
            (MountPhase::Done, None) => MountState::Unmounted,
            (MountPhase::Done, Some(detail)) => MountState::Failed { detail },
        };
        Self {
            drive_id: hex(&report.drive_id),
            mountpoint: report.mountpoint.to_string_lossy().into_owned(),
            state,
            pending_bytes: report.status.pending_bytes,
            pending: report.status.busy(),
            last_commit_at: report.status.last_commit.map(|c| c.at),
        }
    }
}

/// Hears about the mounts whenever one changes. The app implements it.
#[uniffi::export(with_foreign)]
pub trait MountListener: Send + Sync {
    /// Every mount the Client keeps, running or over, now. Called on a thread of the
    /// Client's own.
    fn mounts_changed(&self, mounts: Vec<MountReport>);
}

/// The Coordinator and 0G, signed in.
struct Connection {
    directory: Arc<CoordinatorDirectory>,
    keys: MasterKeys,
    /// Made at the first mount: connecting asks 0G's indexer for its storage nodes.
    storage: Option<Arc<ZeroGStorage>>,
    /// Whether the Coordinator knows this Mac has opened a Drive, since connecting.
    device_recorded: bool,
}

/// What the [`Client`] keeps for its mounts.
pub(crate) struct DriveState {
    network: Network,
    app: ClerkApp,
    secrets: Arc<dyn SecretStore>,
    records: Arc<dyn RecordStore>,
    mounts: Arc<Mounts<Adapter>>,
    connection: Mutex<Option<Connection>>,
    watch: Mutex<Option<MountWatch>>,
}

impl DriveState {
    pub(crate) fn new(
        network: Network,
        app: ClerkApp,
        secrets: Arc<dyn SecretStore>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            network,
            app,
            secrets,
            records: record_store()?,
            mounts: Arc::new(Mounts::new(Arc::new(mount_env()?))),
            connection: Mutex::default(),
            watch: Mutex::default(),
        })
    }

    /// Forgets the Coordinator and 0G connections, as at Sign Out.
    pub(crate) fn disconnect(&self) {
        *lock(&self.connection) = None;
    }

    /// The Coordinator and the Master Keys in `slot`, connecting first if need be.
    fn connected<'a>(
        &self,
        slot: &'a mut Option<Connection>,
    ) -> anyhow::Result<&'a mut Connection> {
        let connection = match slot.take() {
            Some(connection) => connection,
            None => {
                let (directory, keys) = drives::signed_in(self.network, Arc::clone(&self.secrets))?;
                Connection {
                    directory: Arc::new(directory),
                    keys,
                    storage: None,
                    device_recorded: false,
                }
            }
        };
        Ok(slot.insert(connection))
    }

    /// Runs `work` with the Coordinator and the Master Keys, connecting first if need be.
    pub(crate) fn with_directory<T>(
        &self,
        work: impl FnOnce(&dyn DriveDirectory, &MasterKeys) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.with_connection(|c| work(c.directory.as_ref(), &c.keys))
    }

    /// Runs `work` with the Coordinator and the Master Keys, connecting first if need be.
    fn with_connection<T>(
        &self,
        work: impl FnOnce(&Connection) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut slot = lock(&self.connection);
        work(self.connected(&mut slot)?)
    }

    fn list(&self) -> anyhow::Result<DriveList> {
        self.with_connection(|c| Ok(drives::list(c.directory.as_ref(), &c.keys)?.into()))
    }

    fn create(&self, name: &str, workspace_id: Option<&str>) -> anyhow::Result<DriveInfo> {
        self.with_connection(|c| {
            let made = match workspace_id {
                None => drives::init(c.directory.as_ref(), &c.keys, name)?,
                Some(id) => drives::create(c.directory.as_ref(), &c.keys, id, name)?,
            };
            Ok(DriveInfo::from(&made))
        })
    }

    fn recover(&self, recovery_key: &str) -> anyhow::Result<DriveList> {
        self.with_connection(|c| {
            Ok(drives::recover(c.directory.as_ref(), &c.keys, recovery_key)?.into())
        })
    }

    fn recovery_key(&self) -> anyhow::Result<Option<RecoveryKey>> {
        self.with_connection(|c| {
            Ok(recovery::recovery_key(c.directory.as_ref(), &c.keys)?.map(RecoveryKey::from))
        })
    }

    fn mark_recovery_key_copied(&self) -> anyhow::Result<()> {
        self.with_connection(|c| c.directory.mark_recovery_key_copied())
    }

    fn reminds_of_recovery_key(&self) -> anyhow::Result<bool> {
        self.with_connection(|c| recovery::reminds(c.directory.as_ref(), &c.keys))
    }

    /// Tells the Coordinator this Mac opened a Drive, once per connection. A failure only
    /// means the reminder to copy the Recovery Key may show a while longer, so it is logged
    /// and the mount goes on.
    fn record_device(&self, connection: &mut Connection) {
        if connection.device_recorded {
            return;
        }
        match devices::record_this_device(
            connection.directory.as_ref(),
            &self.app,
            self.secrets.as_ref(),
        ) {
            Ok(()) => connection.device_recorded = true,
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "recording this Mac's device ID")
            }
        }
    }

    /// Drive `drive_id`, the Coordinator and 0G, for mounting it, connecting first if need be.
    fn mount_parts(
        &self,
        drive_id: &[u8; 32],
    ) -> anyhow::Result<(NamedDrive, Arc<dyn DriveDirectory>, Arc<ZeroGStorage>)> {
        let mut slot = lock(&self.connection);
        let connection = self.connected(&mut slot)?;
        let drive = drives::open_by_id(connection.directory.as_ref(), &connection.keys, drive_id)?;
        self.record_device(connection);
        let storage = match &connection.storage {
            Some(storage) => Arc::clone(storage),
            None => {
                let storage = Arc::new(slashfs_client::network::connect(
                    self.network,
                    Access::Write(Arc::clone(&self.secrets)),
                )?);
                connection.storage = Some(Arc::clone(&storage));
                storage
            }
        };
        let directory = Arc::clone(&connection.directory) as Arc<dyn DriveDirectory>;
        Ok((drive, directory, storage))
    }

    /// How the app mounts `drive`: at `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive
    /// ID>` (ADR-0021), clearing a dead mount of it first,
    /// and keeping the lost-Pending record while it quits.
    fn options(&self, drive: &NamedDrive) -> anyhow::Result<MountOptions> {
        Ok(MountOptions {
            clear_dead_mount: true,
            records: Some(Arc::clone(&self.records)),
            ..MountOptions::new(mount::default_mountpoint(drive)?)
        })
    }

    fn mount(&self, drive_id: &[u8; 32]) -> anyhow::Result<()> {
        let (drive, directory, storage) = self.mount_parts(drive_id)?;
        let options = self.options(&drive)?;
        self.mounts.mount(storage, directory, drive, options)
    }
}

#[uniffi::export]
impl Client {
    /// Every Drive on the account, as this Mac sees them. The first call after sign-in
    /// connects to the Coordinator.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if nobody is signed in, or the Coordinator or the
    /// Keychain fails.
    pub async fn drives(&self) -> Result<DriveList, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.list()).await??)
    }

    /// Makes a Drive called `name` in the Workspace `workspace_id`, or with none in the
    /// personal Workspace, setting slashfs up on this Mac first if need be. The account's
    /// first Drive also makes the Master Key, which the app never shows unless asked. Every
    /// Member of a shared Workspace can make its Drives. It is not mounted.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::DriveNameInvalid`] or [`ClientError::DriveNameTaken`] for a
    /// name it can't have, [`ClientError::NeedsRecoveryKey`] if the account has Drives
    /// this Mac can't open yet, and [`ClientError::Failed`] if this Mac opens no such
    /// Workspace, nobody is signed in or the Coordinator or the Keychain fails.
    pub async fn create_drive(
        &self,
        name: String,
        workspace_id: Option<String>,
    ) -> Result<DriveInfo, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.create(&name, workspace_id.as_deref())).await??)
    }

    /// Keeps the Master Key that `recovery_key` spells, as the 24 words or the code, on this
    /// Mac, once it opens the account's personal Workspace, and returns the Drives as this
    /// Mac now sees them.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::RecoveryKeyInvalid`] if the text is not a Recovery Key,
    /// [`ClientError::NothingToRecover`] if the account is not set up yet, and
    /// [`ClientError::WrongRecoveryKey`] if it does not open it; nothing is kept then.
    /// Returns [`ClientError::Failed`] if nobody is signed in or the Coordinator or the
    /// Keychain fails.
    pub async fn recover(&self, recovery_key: String) -> Result<DriveList, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.recover(&recovery_key)).await??)
    }

    /// The Recovery Key of the Master Key this Mac keeps for the signed-in account, if it
    /// keeps one, for "Show Recovery Key". The app asks for the Mac's login password or
    /// Touch ID first.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if nobody is signed in, or the Coordinator or the
    /// Keychain fails.
    pub async fn recovery_key(&self) -> Result<Option<RecoveryKey>, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.recovery_key()).await??)
    }

    /// Records that the user copied their Recovery Key, so no Mac reminds them again.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if nobody is signed in, or the Coordinator fails.
    pub async fn mark_recovery_key_copied(&self) -> Result<(), ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.mark_recovery_key_copied()).await??)
    }

    /// Whether to remind the user to copy their Recovery Key: this Mac keeps the Master
    /// Key, the account has opened Drives on at most one Mac, and the user hasn't copied it.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if nobody is signed in, or the Coordinator or the
    /// Keychain fails.
    pub async fn reminds_of_recovery_key(&self) -> Result<bool, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.reminds_of_recovery_key()).await??)
    }

    /// Starts mounting Drive `drive_id` in its folder under `~/slashfs` (ADR-0021), which the
    /// listener's reports name. It returns once the mount
    /// has started; the [`MountListener`] hears how it goes. The first mount connects to
    /// 0G.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the ID is not a Drive this Mac opens, the Drive
    /// is still mounted here, or the Coordinator, 0G or the Keychain fails.
    pub async fn mount(&self, drive_id: String) -> Result<(), ClientError> {
        let id = parse_drive_id(&drive_id)?;
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.mount(&id)).await??)
    }

    /// Unmounts Drive `drive_id`, which then uploads what it has Pending; the
    /// [`MountListener`] hears when it is over. A Drive that is not mounted is left be.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the ID is not valid, or the unmount fails, as
    /// when files are open on the Drive.
    pub async fn unmount(&self, drive_id: String) -> Result<(), ClientError> {
        let id = parse_drive_id(&drive_id)?;
        let mounts = Arc::clone(&self.drives.mounts);
        on_thread(move || mounts.unmount(&id, false))
            .await?
            .context("unmounting the Drive")?;
        Ok(())
    }

    /// Unmounts every Drive, forcibly if files are open on it, and waits until each has
    /// Committed what it had Pending, however long that takes, or until
    /// [`Client::discard_pending`] gives up on it.
    pub async fn unmount_all(&self) {
        let mounts = Arc::clone(&self.drives.mounts);
        // Only fails if its thread can't start, and then nothing is left to wait for.
        let _ = on_thread(move || mounts.unmount_all(true)).await;
    }

    /// Gives up on what every Drive being unmounted still has Pending ("Quit Anyway"), so
    /// a waiting [`Client::unmount_all`] returns within moments. What was given up on is
    /// lost. Call it only while unmounting every Drive: a Drive still mounted would also
    /// give up on its Pending when unmounted.
    pub fn discard_pending(&self) {
        self.drives.mounts.discard_all();
    }

    /// Gives up on what every Drive still has to upload once `within` has passed, as at
    /// logout, when macOS allows only so long. A waiting [`Client::unmount_all`] returns
    /// soon after. Unlike [`Client::discard_pending`], each Drive's lost-Pending record
    /// stays, so [`Client::take_lost_pending`] tells the next start what was lost.
    pub fn give_up_pending_after(&self, within: Duration) {
        self.drives.mounts.quit_all_by(Instant::now() + within);
    }

    /// Force-unmounts every slashfs Drive on this Mac whose server is gone, as a crash
    /// leaves them. Calls on such a mount hang until then. Drives that another process,
    /// such as the CLI, still serves are left be. It reads neither the network nor the
    /// Keychain, so the app calls it first at every start.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the mount table can't be read.
    pub async fn clear_dead_mounts(&self) -> Result<(), ClientError> {
        let mounts = Arc::clone(&self.drives.mounts);
        on_thread(move || mounts.clear_dead_mounts()).await??;
        Ok(())
    }

    /// The Pending bytes of file content that Drive `drive_id` was quitting with when the
    /// app last stopped before uploading them (0 when only names or folders changed), or
    /// `None` if nothing was lost. Each loss is told once: the record goes.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the ID is not valid, or the record can't be read
    /// or deleted.
    pub async fn take_lost_pending(&self, drive_id: String) -> Result<Option<u64>, ClientError> {
        let id = parse_drive_id(&drive_id)?;
        let records = Arc::clone(&self.drives.records);
        Ok(on_thread(move || records::take_lost_pending(records.as_ref(), &id)).await??)
    }

    /// Tells `listener` about every mount now, then whenever one changes, until another
    /// listener replaces it.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the thread that watches can't start.
    pub fn watch_mounts(&self, listener: Arc<dyn MountListener>) -> Result<(), ClientError> {
        let watch = self.drives.mounts.watch(WATCH_EVERY, move |reports| {
            listener.mounts_changed(reports.into_iter().map(MountReport::from).collect());
        })?;
        // The earlier watch stops when dropped, outside the lock.
        let earlier = lock(&self.drives.watch).replace(watch);
        drop(earlier);
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `bytes` in lowercase hex.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            // Writing to a String can't fail.
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// A Drive ID from its lowercase hex.
pub(crate) fn parse_drive_id(hex: &str) -> Result<[u8; 32], ClientError> {
    let invalid = || ClientError::Failed {
        detail: format!("{hex:?} is not a Drive ID"),
    };
    if hex.len() != 64 || !hex.is_ascii() {
        return Err(invalid());
    }
    let mut id = [0u8; 32];
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for (byte, pair) in id.iter_mut().zip(pairs) {
        let pair = std::str::from_utf8(pair).map_err(|_| invalid())?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| invalid())?;
    }
    Ok(id)
}
