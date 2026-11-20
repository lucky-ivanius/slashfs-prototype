//! The user's Drives and their mounts, for the app's menu (SPEC §5.8).
//!
//! [`Client::drives`] lists every Drive on the account. [`Client::mount`] and
//! [`Client::unmount`] mount a Drive at `~/slashfs/<name>` and unmount it, by Drive ID, which
//! is how the app remembers them. [`Client::watch_mounts`] tells a [`MountListener`] about
//! every mount whenever one changes, and [`Client::unmount_all`] unmounts them all and
//! waits until what they had Pending is Committed, as Quit does.
//!
//! The Relayer and 0G are connected at the first call that needs them, once the user is
//! signed in, and kept until Sign Out.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use slashfs_client::drives::{self, RelayerDirectory};
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{self, MountEnv, MountOptions, MountPhase, MountWatch, Mounts};
use slashfs_client::network::Access;
use slashfs_client::{Network, SecretStore};
use slashfs_core::storage::zero_g::ZeroGStorage;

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

/// One of the user's Drives.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DriveInfo {
    /// The Drive's ID, in lowercase hex. It is public (SPEC §8), so the app may keep it.
    pub id: String,
    /// The Drive's name. It is private: the app shows it but keeps it nowhere.
    pub name: String,
}

/// The user's Drives as this Mac sees them.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DriveList {
    /// The Drives this Mac's Master Key opens.
    pub drives: Vec<DriveInfo>,
    /// How many of the account's Drives it does not open. A Mac with no Master Key opens
    /// none, and needs the Recovery Phrase.
    pub unopened: u32,
}

/// Why a mounted Drive takes no changes (SPEC §5.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ReadOnlyReason {
    /// Another holder has the Writer Lease, as when another Mac is writing to the Drive.
    HeldElsewhere,
    /// This mount lost the Writer Lease while it could not renew it, as when offline.
    /// What it has Pending can't be Committed.
    LeaseLost,
}

impl From<mount::ReadOnlyReason> for ReadOnlyReason {
    fn from(reason: mount::ReadOnlyReason) -> Self {
        match reason {
            mount::ReadOnlyReason::HeldElsewhere => Self::HeldElsewhere,
            mount::ReadOnlyReason::LeaseLost => Self::LeaseLost,
        }
    }
}

/// Where a mount is in its life.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum MountState {
    /// Claiming the Writer Lease and mounting.
    Mounting,
    /// Mounted, and changes are Committed.
    Writable,
    /// Mounted, but it takes no changes.
    ReadOnly {
        /// Why.
        reason: ReadOnlyReason,
    },
    /// Unmounted, and Committing what is still Pending.
    Unmounting,
    /// Over, after an unmount by the app or by the user, as with Eject in Finder.
    Unmounted,
    /// Over, because the mount failed.
    Failed {
        /// Why, in English, for diagnosis.
        detail: String,
    },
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
        let state = match (report.phase, report.status.state, report.failure) {
            (MountPhase::Starting, ..) => MountState::Mounting,
            (MountPhase::Serving, mount::MountState::ReadOnly(reason), _) => MountState::ReadOnly {
                reason: reason.into(),
            },
            // A serving mount is never `NotMounted`.
            (MountPhase::Serving, ..) => MountState::Writable,
            (MountPhase::Quitting, ..) => MountState::Unmounting,
            (MountPhase::Done, _, None) => MountState::Unmounted,
            (MountPhase::Done, _, Some(detail)) => MountState::Failed { detail },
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

/// The Relayer and 0G, signed in.
struct Connection {
    directory: Arc<RelayerDirectory>,
    keys: MasterKeys,
    /// Made at the first mount: connecting asks 0G's indexer for its storage nodes.
    storage: Option<Arc<ZeroGStorage>>,
}

/// What the [`Client`] keeps for its mounts.
pub(crate) struct DriveState {
    network: Network,
    secrets: Arc<dyn SecretStore>,
    mounts: Arc<Mounts<Adapter>>,
    connection: Mutex<Option<Connection>>,
    watch: Mutex<Option<MountWatch>>,
}

impl DriveState {
    pub(crate) fn new(network: Network, secrets: Arc<dyn SecretStore>) -> anyhow::Result<Self> {
        Ok(Self {
            network,
            secrets,
            mounts: Arc::new(Mounts::new(Arc::new(mount_env()?))),
            connection: Mutex::default(),
            watch: Mutex::default(),
        })
    }

    /// Forgets the Relayer and 0G connections, as at Sign Out.
    pub(crate) fn disconnect(&self) {
        *lock(&self.connection) = None;
    }

    /// The Relayer and the Master Keys in `slot`, connecting first if need be.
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
                }
            }
        };
        Ok(slot.insert(connection))
    }

    fn list(&self) -> anyhow::Result<DriveList> {
        let mut slot = lock(&self.connection);
        let connection = self.connected(&mut slot)?;
        let listed = drives::list(connection.directory.as_ref(), &connection.keys)?;
        Ok(DriveList {
            drives: listed
                .drives
                .into_iter()
                .map(|d| DriveInfo {
                    id: hex(&d.drive.id),
                    name: d.name,
                })
                .collect(),
            unopened: u32::try_from(listed.unopened).unwrap_or(u32::MAX),
        })
    }

    fn mount(&self, drive_id: &[u8; 32]) -> anyhow::Result<()> {
        let (drive, directory, storage) = {
            let mut slot = lock(&self.connection);
            let connection = self.connected(&mut slot)?;
            let drive =
                drives::open_by_id(connection.directory.as_ref(), &connection.keys, drive_id)?;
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
            (drive, Arc::clone(&connection.directory), storage)
        };
        let mountpoint = mount::default_mountpoint(&drive.name)?;
        self.mounts
            .mount(storage, directory, drive, MountOptions::new(mountpoint))
    }
}

#[uniffi::export]
impl Client {
    /// Every Drive on the account, as this Mac sees them. The first call after sign-in
    /// connects to the Relayer.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if nobody is signed in, or the Relayer or the
    /// Keychain fails.
    pub async fn drives(&self) -> Result<DriveList, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.list()).await??)
    }

    /// Starts mounting Drive `drive_id` at `~/slashfs/<name>`. It returns once the mount
    /// has started; the [`MountListener`] hears how it goes. The first mount connects to
    /// 0G.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the ID is not a Drive this Mac opens, the Drive
    /// is still mounted here, or the Relayer, 0G or the Keychain fails.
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
    /// Committed what it had Pending, however long that takes.
    pub async fn unmount_all(&self) {
        let mounts = Arc::clone(&self.drives.mounts);
        // Only fails if its thread can't start, and then nothing is left to wait for.
        let _ = on_thread(move || mounts.unmount_all(true)).await;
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
fn hex(bytes: &[u8]) -> String {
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
fn parse_drive_id(hex: &str) -> Result<[u8; 32], ClientError> {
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
