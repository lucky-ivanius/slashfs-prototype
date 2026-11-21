//! The user's Drives and their mounts, for the app's menu (SPEC §5.8).
//!
//! [`Client::drives`] lists every Drive on the account. [`Client::mount`] and
//! [`Client::unmount`] mount a Drive at `~/slashfs/<name>` and unmount it, by Drive ID, which
//! is how the app remembers them. [`Client::watch_mounts`] tells a [`MountListener`] about
//! every mount whenever one changes, and [`Client::unmount_all`] unmounts them all and
//! waits until what they had Pending is Committed, as Quit does, or until
//! [`Client::discard_pending`] gives up on it ("Quit Anyway").
//!
//! [`Client::take_over`] makes a Drive mounted read-only writable here, once the device
//! writing to it has Committed what it had Pending ("Make writable here", SPEC §5.6), and
//! [`Client::cancel_take_over`] stops the wait.
//!
//! Setting up: [`Client::create_drive`] makes a Drive, and the first time also the Master
//! Key, whose Recovery Phrase it returns; [`Client::recover`] puts the Master Key on this Mac
//! from the Recovery Phrase; and [`Client::recovery_phrase`] reads the phrase back, for the
//! app to show until the user has written it down.
//!
//! Restarts (SPEC §5.7): every mount claims the Writer Lease with the holder ID this Mac
//! keeps for the Drive (ADR-0012), so a restart after a crash gets back the lease its killed
//! run held and mounts writable. [`Client::clear_dead_mounts`] force-unmounts what a crash
//! left on a dead server, and each mount clears its own as well. While a mount quits with
//! something Pending, it keeps the lost-Pending record in
//! `~/Library/Application Support/slashfs`, and [`Client::take_lost_pending`] reads it at
//! the next start. At logout, [`Client::give_up_pending_after`] sets how long the Drives
//! have left to upload.
//!
//! The Relayer and 0G are connected at the first call that needs them, once the user is
//! signed in, and kept until Sign Out.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context;
use slashfs_client::drives::{self, DriveDirectory, NamedDrive, RelayerDirectory};
use slashfs_client::holder::kept_holder;
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{
    self, MountEnv, MountOptions, MountPhase, MountWatch, Mounts, TakeOverPhase, TakeOverState,
};
use slashfs_client::network::Access;
use slashfs_client::records::{self, RecordStore};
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

/// A Drive [`Client::create_drive`] made. Its `Debug` output leaves the Recovery Phrase
/// out.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct CreatedDrive {
    /// The new Drive.
    pub drive: DriveInfo,
    /// The Recovery Phrase to show the user, when this made the account's first Drive and
    /// with it the Master Key. Later Drives share that key and return none.
    pub recovery_phrase: Option<String>,
}

impl std::fmt::Debug for CreatedDrive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedDrive")
            .field("drive", &self.drive)
            .field("shows_recovery_phrase", &self.recovery_phrase.is_some())
            .finish()
    }
}

impl From<drives::DriveList> for DriveList {
    fn from(list: drives::DriveList) -> Self {
        Self {
            drives: list.drives.iter().map(DriveInfo::from).collect(),
            unopened: u32::try_from(list.unopened).unwrap_or(u32::MAX),
        }
    }
}

impl From<&drives::NamedDrive> for DriveInfo {
    fn from(drive: &drives::NamedDrive) -> Self {
        Self {
            id: hex(&drive.drive.id),
            name: drive.name.clone(),
        }
    }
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
    /// Mounted read-only, and taking the Writer Lease over ([`Client::take_over`]): waiting
    /// while the device holding it Commits what it has Pending, then mounting again,
    /// writable.
    TakingOver,
    /// Another device asked for the Writer Lease. The mount takes no more changes, and
    /// Commits what it has Pending before it lets go and turns
    /// [`ReadOnly`](Self::ReadOnly).
    HandingOver,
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
    /// On a read-only mount, since when the Head it shows is known to have been the
    /// Drive's latest: when it mounted, or when its own last Commit landed.
    pub head_as_of: Option<SystemTime>,
    /// Why the last take-over of this read-only mount failed, in English, for diagnosis.
    /// The Drive stayed read-only.
    pub take_over_failure: Option<String>,
}

impl From<mount::MountReport> for MountReport {
    fn from(report: mount::MountReport) -> Self {
        let handing_over = report.status.take_over == Some(TakeOverPhase::HandingOver);
        let take_over_failure = match &report.take_over {
            Some(TakeOverState::Failed(detail)) => Some(detail.clone()),
            _ => None,
        };
        let state = match (report.phase, report.status.state, report.failure) {
            // A take-over runs on a read-only mount, so it comes before the mount's own
            // phase. Once the lease is handed over it can't be cancelled, and the Drive is
            // mounting again.
            _ if report.take_over == Some(TakeOverState::Waiting) => MountState::TakingOver,
            _ if report.take_over == Some(TakeOverState::Switching) => MountState::Mounting,
            // The read-only mount ended for the take-over, so the Drive did not mount again
            // because of it, not because the user ejected it.
            (MountPhase::Done, _, None) if take_over_failure.is_some() => MountState::Failed {
                detail: take_over_failure.clone().unwrap_or_default(),
            },
            (MountPhase::Starting, ..) => MountState::Mounting,
            (MountPhase::Serving, mount::MountState::ReadOnly(_), _) if handing_over => {
                MountState::HandingOver
            }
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
            head_as_of: report.status.head_as_of,
            take_over_failure,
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
    records: Arc<dyn RecordStore>,
    mounts: Arc<Mounts<Adapter>>,
    connection: Mutex<Option<Connection>>,
    watch: Mutex<Option<MountWatch>>,
}

impl DriveState {
    pub(crate) fn new(network: Network, secrets: Arc<dyn SecretStore>) -> anyhow::Result<Self> {
        Ok(Self {
            network,
            secrets,
            records: record_store()?,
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

    /// Runs `work` with the Relayer and the Master Keys, connecting first if need be.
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

    fn create(&self, name: &str) -> anyhow::Result<CreatedDrive> {
        self.with_connection(|c| {
            let made = drives::init(c.directory.as_ref(), &c.keys, name)?;
            Ok(CreatedDrive {
                drive: DriveInfo::from(&made.drive),
                recovery_phrase: made.recovery_phrase,
            })
        })
    }

    fn recover(&self, phrase: &str) -> anyhow::Result<DriveList> {
        self.with_connection(|c| Ok(drives::recover(c.directory.as_ref(), &c.keys, phrase)?.into()))
    }

    fn recovery_phrase(&self) -> anyhow::Result<Option<String>> {
        self.with_connection(|c| drives::recovery_phrase(c.directory.as_ref(), &c.keys))
    }

    /// Drive `drive_id`, the Relayer and 0G, for mounting it, connecting first if need be.
    fn mount_parts(
        &self,
        drive_id: &[u8; 32],
    ) -> anyhow::Result<(NamedDrive, Arc<dyn DriveDirectory>, Arc<ZeroGStorage>)> {
        let mut slot = lock(&self.connection);
        let connection = self.connected(&mut slot)?;
        let drive = drives::open_by_id(connection.directory.as_ref(), &connection.keys, drive_id)?;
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

    /// How the app mounts `drive`: at `~/slashfs/<name>`, claiming the Writer Lease with the
    /// holder ID this Mac keeps for it, so a restart after a crash gets the lease back
    /// (ADR-0012); clearing a dead mount of it first; and keeping the lost-Pending record
    /// while it quits. Only one copy of the app runs, so only it uses the kept holder.
    fn options(&self, drive: &NamedDrive) -> anyhow::Result<MountOptions> {
        Ok(MountOptions {
            holder: kept_holder(self.secrets.as_ref(), &drive.drive.id)?,
            clear_dead_mount: true,
            records: Some(Arc::clone(&self.records)),
            ..MountOptions::new(mount::default_mountpoint(&drive.name)?)
        })
    }

    fn mount(&self, drive_id: &[u8; 32]) -> anyhow::Result<()> {
        let (drive, directory, storage) = self.mount_parts(drive_id)?;
        let options = self.options(&drive)?;
        self.mounts.mount(storage, directory, drive, options)
    }

    fn take_over(&self, drive_id: &[u8; 32]) -> anyhow::Result<()> {
        let (drive, directory, storage) = self.mount_parts(drive_id)?;
        let options = self.options(&drive)?;
        self.mounts.take_over(storage, directory, drive, options)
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

    /// Makes a Drive called `name`, setting slashfs up on this Mac first if need be. The
    /// account's first Drive also makes the Master Key, and returns its Recovery Phrase for
    /// the app to show once. It is not mounted.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::DriveNameInvalid`] or [`ClientError::DriveNameTaken`] for a
    /// name it can't have, [`ClientError::NeedsRecoveryPhrase`] if the account has Drives
    /// this Mac can't open yet, and [`ClientError::Failed`] if nobody is signed in or the
    /// Relayer or the Keychain fails.
    pub async fn create_drive(&self, name: String) -> Result<CreatedDrive, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.create(&name)).await??)
    }

    /// Keeps the Master Key `phrase` spells on this Mac, once it opens at least one of the
    /// account's Drives, and returns the Drives as this Mac now sees them.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::RecoveryPhraseInvalid`] if `phrase` is not a Recovery Phrase,
    /// [`ClientError::NothingToRecover`] if the account has no Drives, and
    /// [`ClientError::RecoveryPhraseOpensNoDrives`] if it opens none of them; nothing is kept
    /// then. Returns [`ClientError::Failed`] if nobody is signed in or the Relayer or the
    /// Keychain fails.
    pub async fn recover(&self, phrase: String) -> Result<DriveList, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.recover(&phrase)).await??)
    }

    /// The Recovery Phrase of the Master Key this Mac keeps for the signed-in account, if it
    /// keeps one. The app shows it only while setting up, until the user has retyped some
    /// of its words.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if nobody is signed in, or the Relayer or the
    /// Keychain fails.
    pub async fn recovery_phrase(&self) -> Result<Option<String>, ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.recovery_phrase()).await??)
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

    /// Makes Drive `drive_id`, mounted read-only, writable here: asks the device writing to
    /// it to hand the Writer Lease over, waits while that device uploads what it has
    /// Pending, then mounts the Drive again, writable, from the Head its last Commit made.
    /// It returns once the take-over has started; the [`MountListener`] hears the mount as
    /// [`MountState::TakingOver`] meanwhile. The read-only mount keeps serving until the
    /// lease is handed over.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the ID is not a Drive this Mac opens, the Drive
    /// is not mounted read-only here with nothing Pending, or the Relayer, 0G or the
    /// Keychain fails.
    pub async fn take_over(&self, drive_id: String) -> Result<(), ClientError> {
        let id = parse_drive_id(&drive_id)?;
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || state.take_over(&id)).await??)
    }

    /// Stops the take-over of Drive `drive_id` while it still waits for the other device,
    /// within seconds. The Drive stays read-only. Does nothing once the lease is handed
    /// over, or if no take-over runs.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the ID is not valid.
    pub fn cancel_take_over(&self, drive_id: String) -> Result<(), ClientError> {
        let id = parse_drive_id(&drive_id)?;
        self.drives.mounts.cancel_take_over(&id);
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
    /// leaves them, and returns how many it unmounted. Calls on such a mount hang until
    /// then. Drives that another process, such as the CLI, still serves are left be. It
    /// reads neither the network nor the Keychain, so the app calls it first at every start.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the mount table can't be read.
    pub async fn clear_dead_mounts(&self) -> Result<u32, ClientError> {
        let mounts = Arc::clone(&self.drives.mounts);
        let cleared = on_thread(move || mounts.clear_dead_mounts()).await??;
        Ok(u32::try_from(cleared.len()).unwrap_or(u32::MAX))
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
