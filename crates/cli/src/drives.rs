//! The signed-in user's Drives, by name (SPEC §5.1, ADR-0009).
//!
//! Each Drive's state lives in its Durable Object on the Relayer: its Drive Key, wrapped
//! under the user's Master Key together with the Drive's name, and its Head. The Master
//! Key lives in this Mac's Keychain. To open a Drive by name, the client lists the user's
//! Drives, unwraps each one, and picks the one with that name. The Relayer never sees a
//! name or a key in plaintext.
//!
//! - [`init`] sets slashfs up and makes a Drive. The first time, it creates the Master Key
//!   and returns its Recovery Phrase to show the user.
//! - [`recover`] puts the Master Key back on a Mac from the Recovery Phrase, which is how a
//!   second Mac gets the user's Drives (SPEC §5.6).
//! - [`open`] finds a Drive by name, with its Drive Key and Head.
//! - [`DriveLease`] holds a Drive's Writer Lease for one mount, and moves the Head as its
//!   holder.

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use slashfs_core::crypto::MasterKey;
use slashfs_core::lease::{LEASE_EXPIRY, LeaseClaim, LeaseHolder, LeaseStore};
use slashfs_core::relayer::{DriveListing, DriveRecord, RelayerClient, RelayerError};
use slashfs_core::{Drive, Head, HeadStore};

use crate::json::{CodedError, ErrorCode};
use crate::keys::{KeychainMasterKey, MasterKeyStore};
use crate::sign_in::{self, SessionStore};
use crate::status::human_duration;
use crate::storage_backend::{Network, Services};

/// The name `slashfs init` gives a Drive when the user names none.
pub const DEFAULT_DRIVE_NAME: &str = "Drive";

/// The longest Drive name, in characters.
const MAX_NAME_CHARS: usize = 64;

/// The Relayer's record of the user's Drives (SPEC §4.2).
pub trait DriveDirectory {
    /// Every Drive the user owns, and which account they are signed in as.
    fn list(&self) -> Result<DriveListing>;
    /// Creates a Drive owned by the user, with no Head yet.
    fn create(&self, drive_id: &[u8; 32], wrapped_key: &[u8]) -> Result<()>;
    /// Moves a Drive's Head from `expected` to `head` by compare-and-swap, for `holder`,
    /// which must hold the Writer Lease. Fails with [`RelayerError::HeadMoved`] if the
    /// Head is no longer `expected`, and [`RelayerError::NotLeaseHolder`] if `holder` does
    /// not hold the lease.
    fn move_head(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
        expected: Option<Head>,
        head: Head,
    ) -> Result<()>;
    /// Claims or renews a Drive's Writer Lease for `holder`, or with `take_over` asks the
    /// device holding it to hand it over (SPEC §5.6).
    fn claim_lease(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
        take_over: bool,
    ) -> Result<LeaseClaim>;
    /// Lets go of a Drive's Writer Lease, if `holder` holds it.
    fn release_lease(&self, drive_id: &[u8; 32], holder: &LeaseHolder) -> Result<()>;
}

/// The user's Drives on one network's Relayer, signed in with their Clerk session.
pub struct RelayerDirectory {
    // The client is async; the CLI's commands are not. This runtime only runs its calls.
    runtime: tokio::runtime::Runtime,
    client: RelayerClient,
}

impl RelayerDirectory {
    /// Signs in to `services`' Relayer with the session kept in `sessions`. Each call
    /// takes the session's token afresh, refreshing it when it is about to expire.
    ///
    /// # Errors
    ///
    /// Returns an error telling the user to run `slashfs login` if they are not signed in.
    pub fn connect(
        services: &Services,
        sessions: impl SessionStore + Send + Sync + 'static,
    ) -> Result<Self> {
        // Fail now, with the message that says to log in, rather than on the first call.
        sign_in::access_token(&services.clerk, &sessions)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("starting the Relayer client")?;
        let token = sign_in::SessionToken::new(services.clerk.clone(), sessions);
        Ok(Self {
            runtime,
            client: RelayerClient::with_token(&services.relayer_url, Arc::new(token)),
        })
    }
}

impl DriveDirectory for RelayerDirectory {
    fn list(&self) -> Result<DriveListing> {
        Ok(self.runtime.block_on(self.client.list_drives())?)
    }

    fn create(&self, drive_id: &[u8; 32], wrapped_key: &[u8]) -> Result<()> {
        self.runtime
            .block_on(self.client.create_drive(drive_id, wrapped_key))?;
        Ok(())
    }

    fn move_head(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
        expected: Option<Head>,
        head: Head,
    ) -> Result<()> {
        Ok(self
            .runtime
            .block_on(self.client.move_head(drive_id, holder, expected, head))?)
    }

    fn claim_lease(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
        take_over: bool,
    ) -> Result<LeaseClaim> {
        Ok(self
            .runtime
            .block_on(self.client.claim_lease(drive_id, holder, take_over))?)
    }

    fn release_lease(&self, drive_id: &[u8; 32], holder: &LeaseHolder) -> Result<()> {
        Ok(self
            .runtime
            .block_on(self.client.release_lease(drive_id, holder))?)
    }
}

/// The Writer Lease of one Drive, held by one mount, through the Relayer. It is both the
/// [`LeaseStore`] of the mount's [`LeaseKeeper`](slashfs_core::lease::LeaseKeeper) and the
/// [`HeadStore`] of its Committer, which moves the Head as the lease's holder.
pub struct DriveLease<D> {
    directory: Arc<D>,
    drive_id: [u8; 32],
    holder: LeaseHolder,
}

impl<D: DriveDirectory> DriveLease<D> {
    /// The lease of Drive `drive_id`, held by a new, random holder.
    pub fn new(directory: Arc<D>, drive_id: [u8; 32]) -> Self {
        Self::with_holder(directory, drive_id, LeaseHolder::generate())
    }

    /// The lease of Drive `drive_id`, held by `holder`. The launchd agent keeps its holder
    /// across restarts, so a restart gets back the lease it held (ADR-0012).
    pub fn with_holder(directory: Arc<D>, drive_id: [u8; 32], holder: LeaseHolder) -> Self {
        Self {
            directory,
            drive_id,
            holder,
        }
    }
}

impl<D: DriveDirectory + Send + Sync> LeaseStore for DriveLease<D> {
    fn claim(&self, take_over: bool) -> slashfs_core::Result<LeaseClaim> {
        self.directory
            .claim_lease(&self.drive_id, &self.holder, take_over)
            .map_err(|e| slashfs_core::Error::Lease(e.into()))
    }

    fn release(&self) -> slashfs_core::Result<()> {
        self.directory
            .release_lease(&self.drive_id, &self.holder)
            .map_err(|e| slashfs_core::Error::Lease(e.into()))
    }
}

impl<D: DriveDirectory + Send + Sync> HeadStore for DriveLease<D> {
    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
    ) -> slashfs_core::Result<()> {
        self.directory
            .move_head(drive_id, &self.holder, expected, head)
            .map_err(|e| match e.downcast_ref::<RelayerError>() {
                Some(RelayerError::HeadMoved { current }) => {
                    slashfs_core::Error::HeadMoved { current: *current }
                }
                Some(RelayerError::NotLeaseHolder(_)) => slashfs_core::Error::LeaseLost,
                _ => slashfs_core::Error::Relayer(e.into()),
            })
    }
}

/// The user's Drives on `network`'s Relayer, signed in with the Keychain session, and the
/// Keychain's Master Keys for that network's accounts.
///
/// # Errors
///
/// Returns an error telling the user to run `slashfs login` if they are not signed in.
pub fn signed_in(network: Network) -> Result<(RelayerDirectory, KeychainMasterKey)> {
    let services = Services::for_network(network)?;
    let directory = RelayerDirectory::connect(&services, sign_in::Keychain)
        .with_context(|| format!("signing in to {}", network.label()))?;
    Ok((directory, KeychainMasterKey::for_app(&services.clerk)))
}

/// The user's Drive called `name` on `network`, as [`open`] finds it through
/// [`signed_in`].
///
/// # Errors
///
/// Same as [`open`], plus an error if the user is not signed in to `network`.
pub fn open_signed_in(network: Network, name: &str) -> Result<NamedDrive> {
    check_name(name)?;
    let (directory, keys) = signed_in(network)?;
    open(&directory, &keys, name)
}

/// Tells the user that the Writer Lease of Drive `name` could not be let go, so another Mac
/// waits until it expires.
pub fn warn_lease_kept(name: &str, err: &anyhow::Error) {
    eprintln!(
        "slashfs: could not let go of the Writer Lease of Drive {name:?} ({err:#}); another \
         Mac can write to it within {}",
        human_duration(LEASE_EXPIRY)
    );
}

/// The Head of a Drive that has something in it.
///
/// # Errors
///
/// Returns an error saying how to fill the Drive if it has no Commit yet.
pub fn seeded_head(drive: &NamedDrive) -> Result<Head> {
    drive.head.with_context(|| {
        let name = shell_word(&drive.name);
        format!(
            "Drive {:?} has nothing in it yet; save files into it with `slashfs mount {name}`, \
             or seed it with `slashfs seed {name} <folder>`",
            drive.name,
        )
    })
}

/// `word` as one word for the shell, quoted if it needs to be.
pub fn shell_word(word: &str) -> String {
    let plain = word
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// One of the user's Drives, unwrapped.
#[derive(Debug, Clone)]
pub struct NamedDrive {
    /// The Drive's name.
    pub name: String,
    /// Its ID and Drive Key.
    pub drive: Drive,
    /// Its Head, or `None` before its first Commit.
    pub head: Option<Head>,
}

/// What [`init`] made. Its `Debug` output leaves the Recovery Phrase out.
pub struct Initialized {
    /// The new Drive.
    pub drive: NamedDrive,
    /// The Recovery Phrase to show the user, when this made the account's first Drive.
    /// Later Drives use the same Master Key, so it is not shown again.
    pub recovery_phrase: Option<String>,
}

impl std::fmt::Debug for Initialized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Initialized")
            .field("drive", &self.drive)
            .field("shows_recovery_phrase", &self.recovery_phrase.is_some())
            .finish()
    }
}

/// Checks a name can be a Drive's name. It becomes a folder name under `~/slashfs`.
///
/// # Errors
///
/// Returns an error saying what is wrong with the name.
pub fn check_name(name: &str) -> Result<()> {
    let problem = if name.is_empty() {
        Some("it is empty".to_string())
    } else if name.chars().count() > MAX_NAME_CHARS {
        Some(format!("it is longer than {MAX_NAME_CHARS} characters"))
    } else if name.contains('/') {
        Some("it has a `/` in it".to_string())
    } else if name.starts_with('.') {
        Some("it starts with `.`".to_string())
    } else if name.trim() != name {
        Some("it starts or ends with a space".to_string())
    } else if name.chars().any(char::is_control) {
        Some("it has a control character in it".to_string())
    } else {
        None
    };
    match problem {
        Some(problem) => Err(CodedError::new(
            ErrorCode::InvalidDriveName,
            format!("{name:?} can't be a Drive name: {problem}"),
        )
        .into()),
        None => Ok(()),
    }
}

/// The account's Drives that `master` opens, and how many it does not.
struct Unlocked {
    drives: Vec<NamedDrive>,
    unopened: usize,
}

impl Unlocked {
    fn new(master: &MasterKey, records: Vec<DriveRecord>) -> Self {
        let mut drives = Vec::with_capacity(records.len());
        let mut unopened = 0;
        for record in records {
            match master.unwrap(&record.drive_id, &record.wrapped_key) {
                Ok(unwrapped) => drives.push(NamedDrive {
                    name: unwrapped.name,
                    drive: Drive {
                        id: record.drive_id,
                        key: unwrapped.key,
                    },
                    head: record.head,
                }),
                Err(_) => unopened += 1,
            }
        }
        Self { drives, unopened }
    }

    fn names(&self) -> Vec<String> {
        self.drives.iter().map(|d| d.name.clone()).collect()
    }
}

/// Tells the user to run `slashfs recover`, for `why`: this Mac has no Master Key that opens
/// the account's Drives.
fn run_recover(why: &str) -> anyhow::Error {
    CodedError::new(
        ErrorCode::NoMasterKey,
        format!("{why}; run `slashfs recover` and enter your Recovery Phrase"),
    )
    .into()
}

/// Sets slashfs up on this Mac if needed, and makes a Drive called `name`.
///
/// # Errors
///
/// Returns an error if the name is not valid or already used, if the account has Drives
/// but this Mac has no Master Key that opens them (the user should run `slashfs recover`),
/// or if the Relayer or the Keychain fails.
pub fn init(
    directory: &dyn DriveDirectory,
    keys: &dyn MasterKeyStore,
    name: &str,
) -> Result<Initialized> {
    init_with(directory, keys, name, MasterKey::generate)
}

/// [`init`], with `new_master_key` making the Master Key if this is the account's first
/// Drive and this Mac has none.
///
/// # Errors
///
/// As [`init`].
pub fn init_with(
    directory: &dyn DriveDirectory,
    keys: &dyn MasterKeyStore,
    name: &str,
    new_master_key: impl FnOnce() -> MasterKey,
) -> Result<Initialized> {
    check_name(name)?;
    let DriveListing { user_id, drives } = directory.list()?;
    let first_drive = drives.is_empty();
    let master = match keys.load(&user_id)? {
        Some(master) => master,
        None if first_drive => {
            // Kept before the Drive is made, so a Drive never exists without its key. If
            // making the Drive fails, the retry finds this key and the account still has
            // no Drive, so it shows the phrase then.
            let master = new_master_key();
            keys.save(&user_id, &master)?;
            master
        }
        None => {
            return Err(run_recover(
                "your account already has Drives, and this Mac has no Master Key to open them",
            ));
        }
    };

    let unlocked = Unlocked::new(&master, drives);
    if unlocked.drives.is_empty() && unlocked.unopened > 0 {
        return Err(run_recover(
            "the Master Key on this Mac does not open your account's Drives",
        ));
    }
    if unlocked.drives.iter().any(|d| d.name == name) {
        return Err(CodedError::new(
            ErrorCode::DriveNameTaken,
            format!("you already have a Drive named {name:?}"),
        )
        .into());
    }

    let drive = Drive::generate();
    let wrapped = master.wrap(&drive.id, &drive.key, name)?;
    directory
        .create(&drive.id, &wrapped)
        .with_context(|| format!("making Drive {name:?}"))?;
    Ok(Initialized {
        drive: NamedDrive {
            name: name.to_string(),
            drive,
            head: None,
        },
        recovery_phrase: first_drive.then(|| master.recovery_phrase()),
    })
}

/// Puts the Master Key the Recovery Phrase spells on this Mac, once it is shown to open
/// at least one of the account's Drives. Returns the names of the Drives it opens.
///
/// # Errors
///
/// Returns an error if the phrase is not a valid Recovery Phrase, the account has no
/// Drives, or the phrase opens none of them. Nothing is saved then.
pub fn recover(
    directory: &dyn DriveDirectory,
    keys: &dyn MasterKeyStore,
    phrase: &str,
) -> Result<Vec<String>> {
    let master = MasterKey::from_recovery_phrase(phrase)?;
    let DriveListing { user_id, drives } = directory.list()?;
    if drives.is_empty() {
        return Err(CodedError::new(
            ErrorCode::NothingToRecover,
            "your account has no Drives yet, so there is nothing to recover; run `slashfs \
             init` to set slashfs up",
        )
        .into());
    }
    let unlocked = Unlocked::new(&master, drives);
    if unlocked.drives.is_empty() {
        return Err(CodedError::new(
            ErrorCode::WrongRecoveryPhrase,
            "this Recovery Phrase does not open any of your Drives; check each word and try \
             again",
        )
        .into());
    }
    keys.save(&user_id, &master)?;
    Ok(unlocked.names())
}

/// The user's Drive called `name`, with its Drive Key and Head.
///
/// # Errors
///
/// Returns an error saying what to do if this Mac has no Master Key, the user has no
/// Drive of that name, or the Relayer or the Keychain fails.
pub fn open(
    directory: &dyn DriveDirectory,
    keys: &dyn MasterKeyStore,
    name: &str,
) -> Result<NamedDrive> {
    let mut unlocked = unlock(directory, keys)?;
    if let Some(i) = unlocked.drives.iter().position(|d| d.name == name) {
        return Ok(unlocked.drives.swap_remove(i));
    }
    if unlocked.unopened > 0 {
        return Err(run_recover(&format!(
            "no Drive named {name:?} opens with the Master Key on this Mac, and {} of your \
             Drives were made with another one",
            unlocked.unopened
        )));
    }
    if unlocked.drives.is_empty() {
        bail!(
            "you have no Drives yet; make this one with `slashfs init {}`",
            shell_word(name)
        );
    }
    let mut names: Vec<String> = unlocked.names().iter().map(|n| format!("{n:?}")).collect();
    names.sort();
    bail!(
        "you have no Drive named {name:?}; your Drives are {}",
        names.join(", ")
    )
}

/// Every Drive of the account that this Mac's Master Key opens, in the Relayer's order. An
/// account with no Drives yet needs no Master Key to list them. A Drive made with another
/// Master Key can't be named, so it is left out.
///
/// # Errors
///
/// Returns an error saying to run `slashfs recover` if the account has Drives and this Mac
/// has no Master Key that opens any of them, or an error if the Relayer or the Keychain
/// fails.
pub fn all(directory: &dyn DriveDirectory, keys: &dyn MasterKeyStore) -> Result<Vec<NamedDrive>> {
    let DriveListing { user_id, drives } = directory.list()?;
    if drives.is_empty() {
        return Ok(Vec::new());
    }
    let Some(master) = keys.load(&user_id)? else {
        return Err(run_recover(
            "this Mac has no Master Key to open your Drives",
        ));
    };
    let unlocked = Unlocked::new(&master, drives);
    if unlocked.drives.is_empty() {
        return Err(run_recover(
            "the Master Key on this Mac does not open your account's Drives",
        ));
    }
    Ok(unlocked.drives)
}

/// The user's Drive with ID `drive_id`, with its name, Drive Key and Head. The launchd
/// agent opens its Drive this way, so its job file names no Drive.
///
/// # Errors
///
/// Returns an error saying what to do if this Mac has no Master Key, the account has no
/// Drive with that ID that this Master Key opens, or the Relayer or the Keychain fails.
pub fn open_by_id(
    directory: &dyn DriveDirectory,
    keys: &dyn MasterKeyStore,
    drive_id: &[u8; 32],
) -> Result<NamedDrive> {
    let mut unlocked = unlock(directory, keys)?;
    match unlocked.drives.iter().position(|d| d.drive.id == *drive_id) {
        Some(i) => Ok(unlocked.drives.swap_remove(i)),
        None if unlocked.unopened > 0 => Err(run_recover(
            "this Drive does not open with the Master Key on this Mac",
        )),
        None => bail!("this Drive is not one of your Drives on this network"),
    }
}

/// The account's Drives that this Mac's Master Key opens.
fn unlock(directory: &dyn DriveDirectory, keys: &dyn MasterKeyStore) -> Result<Unlocked> {
    let DriveListing { user_id, drives } = directory.list()?;
    let Some(master) = keys.load(&user_id)? else {
        if drives.is_empty() {
            bail!("slashfs is not set up yet; run `slashfs init` to make your first Drive");
        }
        return Err(run_recover(
            "this Mac has no Master Key to open your Drives",
        ));
    };
    Ok(Unlocked::new(&master, drives))
}

/// In-memory stand-ins for the Relayer and the Keychain, for tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use anyhow::{Result, anyhow};
    use slashfs_core::Head;
    use slashfs_core::crypto::MasterKey;
    use slashfs_core::lease::{LeaseClaim, LeaseHolder, LeaseStatus};
    use slashfs_core::relayer::{DriveListing, DriveRecord, RelayerError};

    use super::DriveDirectory;
    use crate::keys::MasterKeyStore;

    /// A Drive's Writer Lease, as the Relayer keeps it.
    #[derive(Clone, Copy)]
    struct FakeLease {
        holder: LeaseHolder,
        /// The device waiting to take it over.
        take_over: Option<LeaseHolder>,
    }

    /// One account's Drives, kept the way the Relayer keeps them. Writer Leases never
    /// expire here.
    pub struct FakeDirectory {
        user_id: String,
        drives: Mutex<Vec<DriveRecord>>,
        leases: Mutex<HashMap<[u8; 32], FakeLease>>,
        /// How many claims of a Writer Lease there have been, renewals included.
        claims: AtomicUsize,
        /// How many of the next `create` calls fail as if the Relayer were down.
        pub failing_creates: Mutex<usize>,
    }

    impl Default for FakeDirectory {
        fn default() -> Self {
            Self::for_user("user_test")
        }
    }

    impl FakeDirectory {
        /// The Drives of the account `user_id`, which has none yet.
        pub fn for_user(user_id: &str) -> Self {
            Self {
                user_id: user_id.to_string(),
                drives: Mutex::default(),
                leases: Mutex::default(),
                claims: AtomicUsize::new(0),
                failing_creates: Mutex::new(0),
            }
        }

        pub fn drives(&self) -> Vec<DriveRecord> {
            self.drives.lock().unwrap().clone()
        }

        /// Who holds a Drive's Writer Lease.
        pub fn lease_holder(&self, drive_id: &[u8; 32]) -> Option<LeaseHolder> {
            self.leases.lock().unwrap().get(drive_id).map(|l| l.holder)
        }

        /// How many claims of a Writer Lease there have been, renewals included.
        pub fn lease_claims(&self) -> usize {
            self.claims.load(Ordering::SeqCst)
        }

        /// Gives a Drive's Writer Lease to another device, as a mount on another Mac would
        /// take it.
        pub fn lease_to_another_device(&self, drive_id: &[u8; 32]) {
            let lease = FakeLease {
                holder: LeaseHolder::generate(),
                take_over: None,
            };
            self.leases.lock().unwrap().insert(*drive_id, lease);
        }

        /// Moves a Drive's Head as another Commit would, whoever holds the Writer Lease.
        pub fn move_behind_the_clients_back(&self, drive_id: &[u8; 32], head: Head) {
            let mut drives = self.drives.lock().unwrap();
            let drive = drives.iter_mut().find(|d| d.drive_id == *drive_id).unwrap();
            drive.head = Some(head);
        }
    }

    impl DriveDirectory for FakeDirectory {
        fn list(&self) -> Result<DriveListing> {
            Ok(DriveListing {
                user_id: self.user_id.clone(),
                drives: self.drives(),
            })
        }

        fn create(&self, drive_id: &[u8; 32], wrapped_key: &[u8]) -> Result<()> {
            {
                let mut failing = self.failing_creates.lock().unwrap();
                if *failing > 0 {
                    *failing -= 1;
                    return Err(anyhow!("the Relayer is unreachable"));
                }
            }
            let mut drives = self.drives.lock().unwrap();
            if drives.iter().any(|d| d.drive_id == *drive_id) {
                return Err(RelayerError::DriveExists("taken".into()).into());
            }
            drives.push(DriveRecord {
                drive_id: *drive_id,
                wrapped_key: wrapped_key.to_vec(),
                head: None,
            });
            Ok(())
        }

        fn move_head(
            &self,
            drive_id: &[u8; 32],
            holder: &LeaseHolder,
            expected: Option<Head>,
            head: Head,
        ) -> Result<()> {
            let mut drives = self.drives.lock().unwrap();
            let drive = drives
                .iter_mut()
                .find(|d| d.drive_id == *drive_id)
                .ok_or_else(|| RelayerError::DriveNotFound("no such Drive".into()))?;
            if self.lease_holder(drive_id) != Some(*holder) {
                return Err(
                    RelayerError::NotLeaseHolder("not the Writer Lease holder".into()).into(),
                );
            }
            if drive.head != expected {
                return Err(RelayerError::HeadMoved {
                    current: drive.head,
                }
                .into());
            }
            drive.head = Some(head);
            Ok(())
        }

        fn claim_lease(
            &self,
            drive_id: &[u8; 32],
            holder: &LeaseHolder,
            take_over: bool,
        ) -> Result<LeaseClaim> {
            let head = self
                .drives()
                .into_iter()
                .find(|d| d.drive_id == *drive_id)
                .ok_or_else(|| RelayerError::DriveNotFound("no such Drive".into()))?
                .head;
            self.claims.fetch_add(1, Ordering::SeqCst);
            // Leases never expire here, so the holder always has the full time left.
            let expires_in = Duration::from_secs(120);
            let mut leases = self.leases.lock().unwrap();
            let status = match leases.get_mut(drive_id) {
                Some(lease) if lease.holder != *holder => {
                    if take_over {
                        lease.take_over = Some(*holder);
                        LeaseStatus::Waiting { expires_in }
                    } else {
                        LeaseStatus::Elsewhere { expires_in }
                    }
                }
                Some(lease) => LeaseStatus::Held {
                    hand_over: lease.take_over.is_some(),
                },
                None => {
                    let lease = FakeLease {
                        holder: *holder,
                        take_over: None,
                    };
                    leases.insert(*drive_id, lease);
                    LeaseStatus::Held { hand_over: false }
                }
            };
            Ok(LeaseClaim { status, head })
        }

        fn release_lease(&self, drive_id: &[u8; 32], holder: &LeaseHolder) -> Result<()> {
            let mut leases = self.leases.lock().unwrap();
            if let Some(&lease) = leases.get(drive_id)
                && lease.holder == *holder
            {
                match lease.take_over {
                    Some(next) => {
                        let handed = FakeLease {
                            holder: next,
                            take_over: None,
                        };
                        leases.insert(*drive_id, handed);
                    }
                    None => {
                        leases.remove(drive_id);
                    }
                }
            }
            Ok(())
        }
    }

    /// A Keychain holding Master Keys by account.
    #[derive(Default)]
    pub struct MemoryKeys(RefCell<HashMap<String, [u8; 32]>>);

    impl MemoryKeys {
        /// The Master Key kept for the account `FakeDirectory::default` signs in as.
        pub fn bytes(&self) -> Option<[u8; 32]> {
            self.0.borrow().get("user_test").copied()
        }

        /// Deletes every Keychain item.
        pub fn delete(&self) {
            self.0.borrow_mut().clear();
        }
    }

    impl MasterKeyStore for MemoryKeys {
        fn load(&self, user_id: &str) -> Result<Option<MasterKey>> {
            Ok(self
                .0
                .borrow()
                .get(user_id)
                .copied()
                .map(MasterKey::from_bytes))
        }

        fn save(&self, user_id: &str, key: &MasterKey) -> Result<()> {
            self.0
                .borrow_mut()
                .insert(user_id.to_string(), key.to_bytes());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use slashfs_core::manifest::Location;
    use slashfs_core::storage::TxSeq;

    use super::testing::{FakeDirectory, MemoryKeys};
    use super::*;

    fn head(tx_seq: u64) -> Head {
        Head {
            root: Location {
                tx_seq: TxSeq(tx_seq),
                offset: 0,
                length: 120,
            },
        }
    }

    fn message(result: Result<impl std::fmt::Debug>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[test]
    fn the_first_init_creates_the_master_key_and_shows_its_recovery_phrase() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());

        let made = init(&directory, &keys, "Drive").unwrap();

        let phrase = made
            .recovery_phrase
            .expect("the first Drive shows the phrase");
        assert_eq!(phrase.split(' ').count(), 24);
        let stored = keys.bytes().expect("the Master Key is in the Keychain");
        assert_eq!(
            MasterKey::from_recovery_phrase(&phrase).unwrap().to_bytes(),
            stored
        );
        assert_eq!(made.drive.name, "Drive");
        assert_eq!(made.drive.head, None);
        let drives = directory.drives();
        assert_eq!(drives.len(), 1);
        assert_eq!(drives[0].drive_id, made.drive.drive.id);
        assert_eq!(drives[0].head, None);
    }

    #[test]
    fn a_second_account_on_the_same_mac_gets_its_own_master_key_and_phrase() {
        let keys = MemoryKeys::default();
        let alice = FakeDirectory::for_user("user_alice");
        let bob = FakeDirectory::for_user("user_bob");
        let alices = init(&alice, &keys, "Drive")
            .unwrap()
            .recovery_phrase
            .unwrap();

        let bobs = init(&bob, &keys, "Drive").unwrap().recovery_phrase;

        let bobs = bobs.expect("Bob's first Drive shows Bob's phrase");
        assert_ne!(bobs, alices);
        let wrapped = &bob.drives()[0];
        let alices_key = MasterKey::from_recovery_phrase(&alices).unwrap();
        assert!(
            alices_key
                .unwrap(&wrapped.drive_id, &wrapped.wrapped_key)
                .is_err()
        );
        assert_eq!(
            open(&alice, &keys, "Drive").unwrap().drive.id,
            alice.drives()[0].drive_id
        );
    }

    #[test]
    fn a_later_init_makes_another_drive_under_the_same_master_key_without_the_phrase() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        init(&directory, &keys, "Drive").unwrap();
        let master = keys.bytes();

        let made = init(&directory, &keys, "Photos").unwrap();

        assert!(made.recovery_phrase.is_none());
        assert_eq!(keys.bytes(), master);
        assert_eq!(directory.drives().len(), 2);
        assert_ne!(
            directory.drives()[0].drive_id,
            directory.drives()[1].drive_id
        );
    }

    #[test]
    fn the_relayer_gets_the_drive_key_and_name_only_wrapped_under_the_master_key() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());

        let made = init(&directory, &keys, "Tax returns").unwrap();

        let sent = &directory.drives()[0];
        let contains = |needle: &[u8]| sent.wrapped_key.windows(needle.len()).any(|w| w == needle);
        assert!(!contains(&made.drive.drive.key.to_bytes()));
        assert!(!contains(b"Tax returns"));
        let master = MasterKey::from_bytes(keys.bytes().unwrap());
        let unwrapped = master.unwrap(&sent.drive_id, &sent.wrapped_key).unwrap();
        assert_eq!(unwrapped.key.to_bytes(), made.drive.drive.key.to_bytes());
        assert_eq!(unwrapped.name, "Tax returns");
    }

    #[test]
    fn init_refuses_a_name_the_user_already_has() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        init(&directory, &keys, "Drive").unwrap();

        let err = message(init(&directory, &keys, "Drive"));

        assert!(
            err.contains("already have a Drive named \"Drive\""),
            "{err}"
        );
        assert_eq!(directory.drives().len(), 1);
    }

    #[test]
    fn names_that_cannot_be_a_folder_under_slashfs_are_refused() {
        for bad in [
            "",
            "a/b",
            ".hidden",
            "..",
            " padded",
            "tab\there",
            &"x".repeat(65),
        ] {
            assert!(check_name(bad).is_err(), "{bad:?} was accepted");
        }
        for good in ["Drive", "Photos 2026", "Überweisungen", &"x".repeat(64)] {
            assert!(check_name(good).is_ok(), "{good:?} was refused");
        }
    }

    #[test]
    fn init_on_a_mac_without_the_accounts_master_key_says_to_recover_and_changes_nothing() {
        let directory = FakeDirectory::default();
        init(&directory, &MemoryKeys::default(), "Drive").unwrap();
        let new_mac = MemoryKeys::default();

        let err = message(init(&directory, &new_mac, "Photos"));

        assert!(err.contains("slashfs recover"), "{err}");
        assert_eq!(new_mac.bytes(), None);
        assert_eq!(directory.drives().len(), 1);
    }

    #[test]
    fn if_making_the_first_drive_fails_the_retry_still_shows_the_recovery_phrase() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        *directory.failing_creates.lock().unwrap() = 1;
        assert!(init(&directory, &keys, "Drive").is_err());

        let made = init(&directory, &keys, "Drive").unwrap();

        let phrase = made.recovery_phrase.expect("the phrase was never shown");
        assert_eq!(
            MasterKey::from_recovery_phrase(&phrase).unwrap().to_bytes(),
            keys.bytes().unwrap()
        );
    }

    #[test]
    fn open_finds_a_drive_by_name_with_its_key_and_head() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        init(&directory, &keys, "Drive").unwrap();
        let photos = init(&directory, &keys, "Photos").unwrap().drive;
        directory.move_behind_the_clients_back(&photos.drive.id, head(42));

        let opened = open(&directory, &keys, "Photos").unwrap();

        assert_eq!(opened.drive.id, photos.drive.id);
        assert_eq!(opened.drive.key.to_bytes(), photos.drive.key.to_bytes());
        assert_eq!(opened.head, Some(head(42)));
    }

    #[test]
    fn open_by_id_finds_a_drive_with_its_name_key_and_head() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        init(&directory, &keys, "Drive").unwrap();
        let photos = init(&directory, &keys, "Photos").unwrap().drive;
        directory.move_behind_the_clients_back(&photos.drive.id, head(7));

        let opened = open_by_id(&directory, &keys, &photos.drive.id).unwrap();

        assert_eq!(opened.name, "Photos");
        assert_eq!(opened.drive.key.to_bytes(), photos.drive.key.to_bytes());
        assert_eq!(opened.head, Some(head(7)));
    }

    #[test]
    fn opening_an_id_the_account_does_not_have_says_so() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        init(&directory, &keys, "Drive").unwrap();

        let err = message(open_by_id(&directory, &keys, &[9; 32]));

        assert!(err.contains("not one of your Drives"), "{err}");
    }

    #[test]
    fn opening_a_name_the_user_does_not_have_lists_the_names_they_do() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        init(&directory, &keys, "Drive").unwrap();
        init(&directory, &keys, "Photos").unwrap();

        let err = message(open(&directory, &keys, "Music"));

        assert!(err.contains("no Drive named \"Music\""), "{err}");
        assert!(err.contains("\"Drive\", \"Photos\""), "{err}");
    }

    #[test]
    fn opening_a_drive_before_any_init_says_to_run_init() {
        let err = message(open(
            &FakeDirectory::default(),
            &MemoryKeys::default(),
            "Drive",
        ));

        assert!(err.contains("slashfs init"), "{err}");
    }

    #[test]
    fn after_the_keychain_item_is_deleted_the_recovery_phrase_gives_access_again() {
        let (directory, keys) = (FakeDirectory::default(), MemoryKeys::default());
        let made = init(&directory, &keys, "Drive").unwrap();
        directory.move_behind_the_clients_back(&made.drive.drive.id, head(7));
        keys.delete();
        let err = message(open(&directory, &keys, "Drive"));
        assert!(err.contains("slashfs recover"), "{err}");

        let opened_names = recover(&directory, &keys, &made.recovery_phrase.unwrap()).unwrap();

        assert_eq!(opened_names, vec!["Drive".to_string()]);
        let opened = open(&directory, &keys, "Drive").unwrap();
        assert_eq!(opened.drive.key.to_bytes(), made.drive.drive.key.to_bytes());
        assert_eq!(opened.head, Some(head(7)));
    }

    #[test]
    fn a_recovery_phrase_for_another_master_key_is_refused_and_nothing_is_saved() {
        let directory = FakeDirectory::default();
        init(&directory, &MemoryKeys::default(), "Drive").unwrap();
        let new_mac = MemoryKeys::default();
        let someone_elses = MasterKey::generate().recovery_phrase();

        let err = message(recover(&directory, &new_mac, &someone_elses));

        assert!(err.contains("does not open any of your Drives"), "{err}");
        assert_eq!(new_mac.bytes(), None);
    }

    #[test]
    fn a_mistyped_recovery_phrase_is_refused_before_asking_the_relayer() {
        let new_mac = MemoryKeys::default();

        let err = message(recover(
            &FakeDirectory::default(),
            &new_mac,
            "abandon ability",
        ));

        assert!(err.contains("not a valid Recovery Phrase"), "{err}");
        assert_eq!(new_mac.bytes(), None);
    }

    #[test]
    fn recovering_an_account_with_no_drives_says_to_run_init() {
        let phrase = MasterKey::generate().recovery_phrase();

        let err = message(recover(
            &FakeDirectory::default(),
            &MemoryKeys::default(),
            &phrase,
        ));

        assert!(err.contains("slashfs init"), "{err}");
    }
}
