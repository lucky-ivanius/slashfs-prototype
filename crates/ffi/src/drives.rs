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

const WATCH_EVERY: Duration = Duration::from_millis(500);

#[cfg(target_os = "macos")]
pub(crate) type Adapter = slashfs_client::macos::NfsMounts;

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

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DriveInfo {
    pub id: String,
    /// Private: the app shows it but keeps it nowhere
    pub name: String,
    pub workspace_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DriveList {
    pub drives: Vec<DriveInfo>,
    pub unopened: u32,
    pub workspaces: Vec<WorkspaceInfo>,
    pub can_create_workspaces: bool,
    pub invitations: Vec<InvitationInfo>,
    pub joining: Vec<WorkspaceInfo>,
}

#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct RecoveryKey {
    pub words: Vec<String>,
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

/// `Removed` means the account left the Drive's Workspace: the Drive was unmounted, its
/// Pending lost and its keys forgotten
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum MountState {
    Mounting,
    Mounted,
    Unmounting,
    Unmounted,
    Failed { detail: String },
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MountReport {
    pub drive_id: String,
    pub mountpoint: String,
    pub state: MountState,
    pub pending_bytes: u64,
    pub pending: bool,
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

#[uniffi::export(with_foreign)]
pub trait MountListener: Send + Sync {
    /// Gets every mount, running or over. Called on a thread of the Client's own
    fn mounts_changed(&self, mounts: Vec<MountReport>);
}

struct Connection {
    directory: Arc<CoordinatorDirectory>,
    keys: MasterKeys,
    storage: Option<Arc<ZeroGStorage>>,
    device_recorded: bool,
}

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

    pub(crate) fn disconnect(&self) {
        *lock(&self.connection) = None;
    }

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

    pub(crate) fn with_directory<T>(
        &self,
        work: impl FnOnce(&dyn DriveDirectory, &MasterKeys) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.with_connection(|c| work(c.directory.as_ref(), &c.keys))
    }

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

    fn options(&self, drive: &NamedDrive) -> anyhow::Result<MountOptions> {
        Ok(MountOptions {
            network: Some(self.network),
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
    pub async fn drives(&self) -> Result<DriveList, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.list()).await??)
    }

    /// Makes a Drive, and for the account's first Drive also the Master Key. It is not mounted
    pub async fn create_drive(
        &self,
        name: String,
        workspace_id: Option<String>,
    ) -> Result<DriveInfo, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.create(&name, workspace_id.as_deref())).await??)
    }

    /// Keeps the Master Key the 24 words or the code spell, once it opens the account. Nothing
    /// is kept on error
    pub async fn recover(&self, recovery_key: String) -> Result<DriveList, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.recover(&recovery_key)).await??)
    }

    pub async fn recovery_key(&self) -> Result<Option<RecoveryKey>, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.recovery_key()).await??)
    }

    pub async fn mark_recovery_key_copied(&self) -> Result<(), ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.mark_recovery_key_copied()).await??)
    }

    pub async fn reminds_of_recovery_key(&self) -> Result<bool, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.reminds_of_recovery_key()).await??)
    }

    /// Returns once the mount has started. The `MountListener` hears how it goes
    pub async fn mount(&self, drive_id: String) -> Result<(), ClientError> {
        let id = parse_drive_id(&drive_id)?;
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.mount(&id)).await??)
    }

    pub async fn unmount(&self, drive_id: String) -> Result<(), ClientError> {
        let id = parse_drive_id(&drive_id)?;
        let mounts = Arc::clone(&self.drives.mounts);
        on_thread(move || mounts.unmount(&id, false))
            .await?
            .context("unmounting the Drive")?;
        Ok(())
    }

    /// Unmounts every Drive, forcibly, and waits until each has Committed its Pending or
    /// `discard_pending` gives up on it
    pub async fn unmount_all(&self) {
        let mounts = Arc::clone(&self.drives.mounts);
        let _ = on_thread(move || mounts.unmount_all(true)).await;
    }

    /// Gives up on what every unmounting Drive has Pending, which is lost. Call it only while
    /// unmounting every Drive
    pub fn discard_pending(&self) {
        self.drives.mounts.discard_all();
    }

    /// Gives up on all Pending once `within` has passed, as at logout. Unlike `discard_pending`,
    /// it keeps the lost-Pending records
    pub fn give_up_pending_after(&self, within: Duration) {
        self.drives.mounts.quit_all_by(Instant::now() + within);
    }

    /// Force-unmounts Drives whose server is gone, as after a crash. Reads neither the network
    /// nor the Keychain
    pub async fn clear_dead_mounts(&self) -> Result<(), ClientError> {
        let mounts = Arc::clone(&self.drives.mounts);
        on_thread(move || mounts.clear_dead_mounts()).await??;
        Ok(())
    }

    /// The Pending bytes the Drive quit with last time, or `None` if nothing was lost. Deletes
    /// the record, so each loss is told once
    pub async fn take_lost_pending(&self, drive_id: String) -> Result<Option<u64>, ClientError> {
        let id = parse_drive_id(&drive_id)?;
        let records = Arc::clone(&self.drives.records);
        Ok(on_thread(move || records::take_lost_pending(records.as_ref(), &id)).await??)
    }

    pub fn watch_mounts(&self, listener: Arc<dyn MountListener>) -> Result<(), ClientError> {
        let watch = self.drives.mounts.watch(WATCH_EVERY, move |reports| {
            listener.mounts_changed(reports.into_iter().map(MountReport::from).collect());
        })?;
        let earlier = lock(&self.drives.watch).replace(watch);
        drop(earlier);
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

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
