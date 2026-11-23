//! The signed-in user's Drives, by name (SPEC §5.1, ADR-0009).
//!
//! Each Drive's state lives in its Durable Object on the Coordinator: its Drive Key, wrapped
//! under the user's Master Key together with the Drive's name, and its Head. The Master
//! Key lives in the device's [`SecretStore`]. To open a Drive by name, the Client lists the
//! user's Drives, unwraps each one, and picks the one with that name. The Coordinator never
//! sees a name or a key in plaintext.
//!
//! - [`init`] sets slashfs up and makes a Drive. The first time, it creates the Master Key
//!   and returns its Recovery Phrase to show the user.
//! - [`recover`] puts the Master Key back on a device from the Recovery Phrase, which is
//!   how a second Mac gets the user's Drives (SPEC §5.6). [`recovery_phrase`] reads the
//!   phrase back, for an app that shows it while setting up.
//! - [`open`] finds a Drive by name, with its Drive Key and Head, and [`list`] gives every
//!   Drive on the account.
//! - [`DriveLease`] holds a Drive's Writer Lease for one mount, and moves the Head as its
//!   holder.
//!
//! The failures a front end words itself come as a [`DriveError`] inside the
//! [`anyhow::Error`]; a phrase that isn't a Recovery Phrase at all is
//! [`slashfs_core::Error::RecoveryPhrase`].

use std::sync::Arc;

use anyhow::{Context, Result, bail};
use slashfs_core::coordinator::{CoordinatorClient, CoordinatorError, DriveListing, DriveRecord};
use slashfs_core::crypto::MasterKey;
use slashfs_core::lease::{LeaseClaim, LeaseHolder, LeaseStore};
use slashfs_core::{Drive, Head, HeadStore};

use crate::keys::MasterKeys;
use crate::network::{Network, Services};
use crate::secrets::SecretStore;
use crate::sign_in;

/// The name `slashfs init` gives a Drive when the user names none.
pub const DEFAULT_DRIVE_NAME: &str = "Drive";

/// The longest Drive name, in characters.
const MAX_NAME_CHARS: usize = 64;

/// The Coordinator's record of the user's Drives (SPEC §4.2). It is shared between threads: a
/// mount's Commits move the Head while its lease renews.
pub trait DriveDirectory: Send + Sync {
    /// Every Drive the user owns, and which account they are signed in as.
    fn list(&self) -> Result<DriveListing>;
    /// Creates a Drive owned by the user, with no Head yet.
    fn create(&self, drive_id: &[u8; 32], wrapped_key: &[u8]) -> Result<()>;
    /// Moves a Drive's Head from `expected` to `head` by compare-and-swap, for `holder`,
    /// which must hold the Writer Lease. Fails with [`CoordinatorError::HeadMoved`] if the
    /// Head is no longer `expected`, and [`CoordinatorError::NotLeaseHolder`] if `holder` does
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

/// The user's Drives on one network's Coordinator, signed in with their Clerk session.
pub struct CoordinatorDirectory {
    // The client is async; the Drive calls are not. This runtime only runs its calls.
    runtime: tokio::runtime::Runtime,
    client: CoordinatorClient,
}

impl std::fmt::Debug for CoordinatorDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoordinatorDirectory")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

impl CoordinatorDirectory {
    /// Signs in to `services`' Coordinator with the session kept in `secrets`. Each call takes
    /// the session's token afresh, refreshing it when it is about to expire.
    ///
    /// # Errors
    ///
    /// Returns an error telling the user to run `slashfs login` if they are not signed in.
    pub fn connect(services: &Services, secrets: Arc<dyn SecretStore>) -> Result<Self> {
        // Fail now, with the message that says to log in, rather than on the first call.
        sign_in::access_token(&services.clerk, secrets.as_ref())?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("starting the Coordinator client")?;
        let token = sign_in::SessionToken::new(services.clerk.clone(), secrets);
        Ok(Self {
            runtime,
            client: CoordinatorClient::with_token(&services.coordinator_url, Arc::new(token)),
        })
    }
}

impl DriveDirectory for CoordinatorDirectory {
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

/// The Writer Lease of one Drive, held by one mount, through the Coordinator. It is both the
/// [`LeaseStore`] of the mount's [`LeaseKeeper`](slashfs_core::lease::LeaseKeeper) and the
/// [`HeadStore`] of its Committer, which moves the Head as the lease's holder.
pub struct DriveLease<D: ?Sized> {
    directory: Arc<D>,
    drive_id: [u8; 32],
    holder: LeaseHolder,
}

impl<D: DriveDirectory + ?Sized> DriveLease<D> {
    /// The lease of Drive `drive_id`, held by a new, random holder.
    pub fn new(directory: Arc<D>, drive_id: [u8; 32]) -> Self {
        Self::with_holder(directory, drive_id, LeaseHolder::generate())
    }

    /// The lease of Drive `drive_id`, held by `holder`. A Client that restarts after a
    /// crash claims with the holder it keeps, so it gets back the lease it held (ADR-0012).
    pub fn with_holder(directory: Arc<D>, drive_id: [u8; 32], holder: LeaseHolder) -> Self {
        Self {
            directory,
            drive_id,
            holder,
        }
    }
}

impl<D: DriveDirectory + ?Sized> LeaseStore for DriveLease<D> {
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

impl<D: DriveDirectory + ?Sized> HeadStore for DriveLease<D> {
    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
    ) -> slashfs_core::Result<()> {
        self.directory
            .move_head(drive_id, &self.holder, expected, head)
            .map_err(|e| match e.downcast_ref::<CoordinatorError>() {
                Some(CoordinatorError::HeadMoved { current }) => {
                    slashfs_core::Error::HeadMoved { current: *current }
                }
                Some(CoordinatorError::NotLeaseHolder(_)) => slashfs_core::Error::LeaseLost,
                _ => slashfs_core::Error::Coordinator(e.into()),
            })
    }
}

/// The user's Drives on `network`'s Coordinator, signed in with the session in `secrets`, and
/// the Master Keys `secrets` keeps for that network's accounts.
///
/// # Errors
///
/// Returns an error telling the user to run `slashfs login` if they are not signed in.
pub fn signed_in(
    network: Network,
    secrets: Arc<dyn SecretStore>,
) -> Result<(CoordinatorDirectory, MasterKeys)> {
    let services = Services::for_network(network)?;
    let directory = CoordinatorDirectory::connect(&services, Arc::clone(&secrets))
        .with_context(|| format!("signing in to {}", network.label()))?;
    Ok((directory, MasterKeys::for_app(&services.clerk, secrets)))
}

/// `word` as one word for the shell, quoted if it needs to be.
fn shell_word(word: &str) -> String {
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

/// Why making or recovering a Drive failed, for a front end to tell apart. The CLI shows
/// its message as it is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DriveError {
    /// The name can't be a Drive's name.
    #[error("{name:?} can't be a Drive name: {problem}")]
    InvalidName {
        /// The name the user gave.
        name: String,
        /// What is wrong with it.
        problem: NameProblem,
    },
    /// The user already has a Drive with this name.
    #[error("you already have a Drive named {0:?}")]
    NameTaken(String),
    /// The account has Drives this Mac's Master Key, or lack of one, does not open: the
    /// user must enter their Recovery Phrase first.
    #[error("{why}; run `slashfs recover` and enter your Recovery Phrase")]
    NeedsRecoveryPhrase {
        /// Why, in English, for the CLI.
        why: String,
    },
    /// The account has no Drives, so a Recovery Phrase has nothing to open.
    #[error(
        "your account has no Drives yet, so there is nothing to recover; run `slashfs init` \
         to set slashfs up"
    )]
    NothingToRecover,
    /// The Recovery Phrase is valid but opens none of the account's Drives, so it belongs to
    /// another Master Key. Nothing was saved.
    #[error("this Recovery Phrase does not open any of your Drives; check each word and try again")]
    PhraseOpensNoDrives,
}

/// What is wrong with a Drive name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NameProblem {
    /// It has no characters.
    #[error("it is empty")]
    Empty,
    /// It is longer than 64 characters.
    #[error("it is longer than {MAX_NAME_CHARS} characters")]
    TooLong,
    /// It has a `/`, which can't be in a folder name.
    #[error("it has a `/` in it")]
    Slash,
    /// It starts with `.`, which would hide its folder.
    #[error("it starts with `.`")]
    LeadingDot,
    /// It starts or ends with a space.
    #[error("it starts or ends with a space")]
    EdgeSpace,
    /// It has a control character, such as a tab.
    #[error("it has a control character in it")]
    ControlCharacter,
}

/// Checks a name can be a Drive's name. It becomes a folder name under `~/slashfs`.
///
/// # Errors
///
/// Returns a [`DriveError::InvalidName`] saying what is wrong with the name.
pub fn check_name(name: &str) -> Result<()> {
    let problem = if name.is_empty() {
        Some(NameProblem::Empty)
    } else if name.chars().count() > MAX_NAME_CHARS {
        Some(NameProblem::TooLong)
    } else if name.contains('/') {
        Some(NameProblem::Slash)
    } else if name.starts_with('.') {
        Some(NameProblem::LeadingDot)
    } else if name.trim() != name {
        Some(NameProblem::EdgeSpace)
    } else if name.chars().any(char::is_control) {
        Some(NameProblem::ControlCharacter)
    } else {
        None
    };
    match problem {
        Some(problem) => Err(DriveError::InvalidName {
            name: name.to_string(),
            problem,
        }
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

/// Tells the user to enter their Recovery Phrase, for `why`.
fn run_recover(why: &str) -> anyhow::Error {
    DriveError::NeedsRecoveryPhrase {
        why: why.to_string(),
    }
    .into()
}

/// Sets slashfs up on this Mac if needed, and makes a Drive called `name`.
///
/// # Errors
///
/// Returns an error if the name is not valid or already used, if the account has Drives
/// but this Mac has no Master Key that opens them (the user should run `slashfs recover`),
/// or if the Coordinator or the secret store fails.
pub fn init(directory: &dyn DriveDirectory, keys: &MasterKeys, name: &str) -> Result<Initialized> {
    check_name(name)?;
    let DriveListing { user_id, drives } = directory.list()?;
    let first_drive = drives.is_empty();
    let master = match keys.load(&user_id)? {
        Some(master) => master,
        None if first_drive => {
            // Kept before the Drive is made, so a Drive never exists without its key. If
            // making the Drive fails, the retry finds this key and the account still has
            // no Drive, so it shows the phrase then.
            let master = MasterKey::generate();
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
        return Err(DriveError::NameTaken(name.to_string()).into());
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
/// at least one of the account's Drives. Returns the Drives it opens.
///
/// # Errors
///
/// Returns [`slashfs_core::Error::RecoveryPhrase`] if the phrase is not a valid Recovery
/// Phrase, [`DriveError::NothingToRecover`] if the account has no Drives, and
/// [`DriveError::PhraseOpensNoDrives`] if the phrase opens none of them. Nothing is saved
/// then.
pub fn recover(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    phrase: &str,
) -> Result<DriveList> {
    let master = MasterKey::from_recovery_phrase(phrase)?;
    let DriveListing { user_id, drives } = directory.list()?;
    if drives.is_empty() {
        return Err(DriveError::NothingToRecover.into());
    }
    let Unlocked { drives, unopened } = Unlocked::new(&master, drives);
    if drives.is_empty() {
        return Err(DriveError::PhraseOpensNoDrives.into());
    }
    keys.save(&user_id, &master)?;
    Ok(DriveList { drives, unopened })
}

/// The Recovery Phrase of the Master Key this Mac keeps for the signed-in account, if it
/// keeps one. An app that sets slashfs up shows it until the user has written it down,
/// even across a relaunch, and never after.
///
/// # Errors
///
/// Returns an error if the Coordinator or the secret store fails.
pub fn recovery_phrase(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
) -> Result<Option<String>> {
    let DriveListing { user_id, .. } = directory.list()?;
    Ok(keys.load(&user_id)?.map(|master| master.recovery_phrase()))
}

/// The user's Drive called `name`, with its Drive Key and Head.
///
/// # Errors
///
/// Returns an error saying what to do if this Mac has no Master Key, the user has no
/// Drive of that name, or the Coordinator or the secret store fails.
pub fn open(directory: &dyn DriveDirectory, keys: &MasterKeys, name: &str) -> Result<NamedDrive> {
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

/// The user's Drive with ID `drive_id`, with its name, Drive Key and Head. A Client that
/// remembers Drives by ID, never by name, opens them this way.
///
/// # Errors
///
/// Returns an error saying what to do if this Mac has no Master Key, the account has no
/// Drive with that ID that this Master Key opens, or the Coordinator or the secret store fails.
pub fn open_by_id(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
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

/// The user's Drives as this Mac sees them, from [`list`].
#[derive(Debug, Clone)]
pub struct DriveList {
    /// The Drives this Mac's Master Key opens, in the Coordinator's order.
    pub drives: Vec<NamedDrive>,
    /// How many of the account's Drives it does not open: all of them on a Mac with no
    /// Master Key yet, which needs the Recovery Phrase.
    pub unopened: usize,
}

/// Every Drive on the account, unwrapped with this Mac's Master Key where it can be. Unlike
/// [`open`], a Mac with no Master Key is not an error: it opens none of them.
///
/// # Errors
///
/// Returns an error if the Coordinator or the secret store fails.
pub fn list(directory: &dyn DriveDirectory, keys: &MasterKeys) -> Result<DriveList> {
    let DriveListing { user_id, drives } = directory.list()?;
    let Some(master) = keys.load(&user_id)? else {
        return Ok(DriveList {
            drives: Vec::new(),
            unopened: drives.len(),
        });
    };
    let Unlocked { drives, unopened } = Unlocked::new(&master, drives);
    Ok(DriveList { drives, unopened })
}

/// The account's Drives that this Mac's Master Key opens.
fn unlock(directory: &dyn DriveDirectory, keys: &MasterKeys) -> Result<Unlocked> {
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
