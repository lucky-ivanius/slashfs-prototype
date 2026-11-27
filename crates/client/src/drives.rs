//! The signed-in user's Drives, by name (SPEC §5.1, ADR-0009, ADR-0016).
//!
//! Every Drive belongs to a Workspace, and every account has a personal one. The Coordinator
//! keeps the account's X25519 public key, the personal Workspace's Workspace Key wrapped
//! under the user's Master Key, each shared Workspace's Workspace Key sealed to the
//! account's public key ([`crate::workspaces`]), and, in each Drive's Durable Object, its
//! Drive Key wrapped under the Workspace Key together with the Drive's name, and its Head. The Master Key lives
//! in the device's [`SecretStore`]. To open a Drive by name, the Client lists the account's
//! Workspaces and Drives, unwraps the Workspace Key and then each Drive Key, and picks the
//! Drive with that name. The Coordinator never sees a name or a key in plaintext.
//!
//! - [`init`] sets slashfs up and makes a Drive. The first time, it creates the Master Key,
//!   stores the account's public key and sets up its personal Workspace. It shows the user
//!   nothing: the Master Key reaches their other Macs through iCloud Keychain (ADR-0019).
//!   [`create`] makes a Drive in any Workspace this Mac opens, a shared one included.
//! - [`recover`] puts the Master Key on a device that lacks it from the Recovery Key, as
//!   the 24 words or the code ([`crate::recovery`]), which is how a Mac without iCloud
//!   Keychain gets the user's Drives (SPEC §5.6).
//! - [`open`] finds a Drive by name, with its Drive Key and Head, and [`list`] gives every
//!   Drive on the account, with the invitations to shared Workspaces waiting for it.
//!   Listing as an Admin also seals the Workspace Key to each Member who joined since
//!   ([`crate::workspaces`], ADR-0022). When two of the account's Drives share a name, the one in the
//!   personal Workspace has it, and [`open_in`] names the Workspace to look in.
//! - [`DriveHeads`] reads and moves one Drive's Head for a mount. Several writers may move
//!   it at once; a Commit whose compare-and-swap loses is merged and tried again (SPEC §5.6).
//!   A Commit sealed with an older Drive Key Generation is sealed again with the newest
//!   ([`crate::generations`]).
//!   [`HeadDirectory::live_sync`] hears each move, for a mount to follow. A mount needs only
//!   a [`HeadDirectory`], which an Agent's Coordinator connection also is
//!   ([`crate::agents`]).
//!
//! The failures a front end words itself come as a [`DriveError`] inside the
//! [`anyhow::Error`]; text that isn't a Recovery Key at all is a
//! [`RecoveryKeyError`](crate::recovery::RecoveryKeyError).

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use slashfs_core::coordinator::{
    AccountRecord, AgentRecord, CoordinatorClient, CoordinatorError, CreatedAgent, DriveAccess,
    DriveRecord, Invitation, LiveSync, NewAgent, NewDrive, NewGeneration, NewWorkspaceGeneration,
    WorkspaceRecord,
};
use slashfs_core::crypto::member::WorkspaceKeys;
use slashfs_core::crypto::{DriveKeys, KeyBinding, MasterKey, WorkspaceKey};
use slashfs_core::view::Heard;
use slashfs_core::{Drive, Head, HeadStore};

use crate::devices::DeviceId;
use crate::generations::{self, KeyOpener, SealedKeys};
use crate::keys::MasterKeys;
use crate::network::{Network, Services};
use crate::recovery::RecoveryKey;
use crate::secrets::SecretStore;
use crate::sign_in;
use crate::workspaces::{self, Workspace, WorkspaceError};

/// The name `slashfs init` gives a Drive when the user names none.
pub const DEFAULT_DRIVE_NAME: &str = "Drive";

/// The longest Drive name, in characters.
const MAX_NAME_CHARS: usize = 64;

/// What the Coordinator keeps for the signed-in account: its Workspaces and their Drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The account's Clerk user ID, which its Master Key is kept under.
    pub user_id: String,
    /// The Workspaces the account is a Member of that are set up, the personal one first.
    pub workspaces: Vec<WorkspaceRecord>,
    /// Every Drive in those Workspaces.
    pub drives: Vec<DriveRecord>,
    /// Whether Clerk lets the account make shared Workspaces. The alpha turns this off.
    pub can_create_workspaces: bool,
}

impl Listing {
    /// The account's personal Workspace, once it is set up. Its ID is the account's user ID.
    #[must_use]
    pub fn personal(&self) -> Option<&WorkspaceRecord> {
        self.workspaces
            .iter()
            .find(|w| w.personal && w.workspace_id == self.user_id)
    }
}

/// The Coordinator's record of the Heads of the Drives the caller reaches, a person or an
/// Agent: what a mount reads, moves and follows (SPEC §4.2, §5.6). It is shared between
/// threads: several mounts' Commits move Heads at once.
pub trait HeadDirectory: Send + Sync {
    /// A Drive's Head now, or `None` before its first Commit.
    fn head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>>;
    /// Moves a Drive's Head from `expected` to `head` by compare-and-swap, for a Commit
    /// sealed with Drive Key Generation `generation`. Fails with
    /// [`CoordinatorError::HeadMoved`] if the Head is no longer `expected`, with
    /// [`CoordinatorError::OldGeneration`] if the Drive is at a newer generation, and with
    /// [`CoordinatorError::ReadOnly`] for a read-only Agent.
    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()>;
    /// A Drive's keys as the Coordinator keeps them for the caller, at its newest Drive Key
    /// Generation.
    fn sealed_keys(&self, drive_id: &[u8; 32]) -> Result<SealedKeys>;
    /// Stores a Drive's next Drive Key Generation. Fails with
    /// [`CoordinatorError::OldGeneration`] if another app made it first or the Drive needs
    /// none, with [`CoordinatorError::AgentsChanged`] if it isn't sealed to exactly the
    /// Drive's Agents, and always for an Agent.
    fn add_generation(&self, drive_id: &[u8; 32], generation: &NewGeneration) -> Result<()>;
    /// Opens Live Sync for a Drive: a connection on which its Durable Object says what the
    /// Head is now, then each Head move, in the order the Head moved (SPEC §5.6).
    fn live_sync(&self, drive_id: &[u8; 32]) -> Result<Box<dyn LiveConnection>>;
    /// The Workspace `workspace_id` as the Coordinator keeps it for the caller, with its
    /// newest Workspace Key sealed to them. Fails for an Agent, which has no Workspace Key.
    fn workspace(&self, workspace_id: &str) -> Result<WorkspaceRecord> {
        let _ = workspace_id;
        bail!("an Agent has no Workspace Key")
    }
    /// Keeps the next generation of a shared Workspace's Workspace Key (ADR-0017). Fails
    /// with [`CoordinatorError::OldGeneration`] if another app made it first or the
    /// Workspace needs none, with [`CoordinatorError::MembersChanged`] if it isn't sealed to
    /// exactly the Workspace's Members, and always for an Agent.
    fn add_workspace_generation(
        &self,
        workspace_id: &str,
        generation: &NewWorkspaceGeneration,
    ) -> Result<()> {
        let _ = (workspace_id, generation);
        bail!("an Agent can't make a Workspace Key")
    }
    /// The IDs of the Drives of `workspace_id` the caller reaches that need a new Drive Key
    /// Generation. None for an Agent, which can't make one.
    fn drives_needing_generation(&self, workspace_id: &str) -> Result<Vec<[u8; 32]>> {
        let _ = workspace_id;
        Ok(Vec::new())
    }
}

/// The Coordinator's record of the user's account, Workspaces, Drives and Agents (SPEC
/// §4.2).
pub trait DriveDirectory: HeadDirectory {
    /// The account's Workspaces and their Drives, and which account they are signed in as.
    fn list(&self) -> Result<Listing>;
    /// Stores the account's X25519 public key. Fails with
    /// [`CoordinatorError::AccountKeyExists`] if it has another one.
    fn set_account_key(&self, public_key: &[u8; 32]) -> Result<()>;
    /// The account: its public key, how many devices have opened its Drives, and whether
    /// the user copied their Recovery Key.
    fn account(&self) -> Result<AccountRecord>;
    /// Records that the device `device` opened one of the account's Drives. Recording it
    /// again changes nothing.
    fn record_device(&self, device: &DeviceId) -> Result<()>;
    /// Records that the user copied their Recovery Key.
    fn mark_recovery_key_copied(&self) -> Result<()>;
    /// Sets up the account's personal Workspace with its Workspace Key wrapped under the
    /// Master Key, at the first Drive Key Generation.
    fn create_personal_workspace(&self, wrapped_key: &[u8]) -> Result<()>;
    /// Creates a Drive in one of the account's Workspaces, with no Head yet.
    fn create(&self, drive: &NewDrive) -> Result<()>;
    /// The Agents of a Workspace the account is an Admin of.
    fn agents(&self, workspace_id: &str) -> Result<Vec<AgentRecord>>;
    /// Makes an Agent of a Workspace the account is an Admin of, and returns it with the
    /// Clerk API key it signs in with, which the Coordinator shows only now.
    fn create_agent(&self, workspace_id: &str, agent: &NewAgent) -> Result<CreatedAgent>;
    /// Removes an Agent, whose API key stops working at once. Fails with
    /// [`CoordinatorError::AgentNotFound`] if the Workspace has no such Agent.
    fn remove_agent(&self, workspace_id: &str, agent_id: &[u8; 16]) -> Result<()>;
    /// Makes a shared Workspace called `name`, a Clerk Organization whose first Admin is the
    /// account, and returns its ID. Fails with [`CoordinatorError::WorkspacesOff`] while
    /// Clerk lets the account make none.
    fn create_shared_workspace(&self, name: &str) -> Result<String>;
    /// Sets up a shared Workspace the account is an Admin of, at the first Drive Key
    /// Generation, with its Workspace Key sealed to the account's own public key.
    fn set_up_shared_workspace(&self, workspace_id: &str, sealed_key: &[u8]) -> Result<()>;
    /// Invites `email` to `workspace_id`, which the account is an Admin of. The Coordinator
    /// answers the same whether or not an account has `email` (ADR-0022).
    fn invite(&self, workspace_id: &str, email: &str) -> Result<()>;
    /// The invitations Clerk matched to the account's email addresses, to Workspaces it
    /// isn't a Member of.
    fn invitations(&self) -> Result<Vec<Invitation>>;
    /// Accepts the account's invitation to `workspace_id`. Fails with
    /// [`CoordinatorError::InvitationNotFound`] if there is none, and with
    /// [`CoordinatorError::AccountNotSetUp`] before the account has a public key.
    fn accept_invitation(&self, workspace_id: &str) -> Result<()>;
    /// Declines the account's invitation to `workspace_id`, which is then forgotten.
    fn decline_invitation(&self, workspace_id: &str) -> Result<()>;
    /// Keeps the Workspace Key of `workspace_id`, which the account is an Admin of, sealed
    /// to the Member `user_id` who joined, at `generation`. One an Admin's app sealed to
    /// them first stays.
    fn seal_for_member(
        &self,
        workspace_id: &str,
        user_id: &str,
        generation: u32,
        sealed_key: &[u8],
    ) -> Result<()>;
}

/// One Live Sync connection to a Drive's Durable Object, as a mount follows it. The first
/// thing it hears is [`Heard::Current`].
pub trait LiveConnection: Send {
    /// What the Durable Object says next, waiting up to `wait`. `Ok(None)` if it said
    /// nothing in that time.
    ///
    /// # Errors
    ///
    /// Returns an error once the connection is lost.
    fn next(&mut self, wait: Duration) -> Result<Option<Heard>>;
    /// Asks what the Head is now. The answer comes from [`next`](Self::next), after
    /// everything said before it.
    ///
    /// # Errors
    ///
    /// Returns an error if the connection is lost.
    fn ask_current(&mut self) -> Result<()>;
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
    fn list(&self) -> Result<Listing> {
        // One after the other: at once, both could refresh an expiring session, and Clerk
        // rotates the refresh token.
        let workspaces = self.runtime.block_on(self.client.list_workspaces())?;
        let drives = self.runtime.block_on(self.client.list_drives())?;
        if workspaces.user_id != drives.user_id {
            bail!("the Coordinator answered for two accounts at once; sign in again");
        }
        Ok(Listing {
            user_id: drives.user_id,
            workspaces: workspaces.workspaces,
            drives: drives.drives,
            can_create_workspaces: workspaces.can_create_workspaces,
        })
    }

    fn set_account_key(&self, public_key: &[u8; 32]) -> Result<()> {
        Ok(self
            .runtime
            .block_on(self.client.set_account_key(public_key))?)
    }

    fn account(&self) -> Result<AccountRecord> {
        Ok(self.runtime.block_on(self.client.get_account())?)
    }

    fn record_device(&self, device: &DeviceId) -> Result<()> {
        self.runtime
            .block_on(self.client.record_device(device.as_bytes()))?;
        Ok(())
    }

    fn mark_recovery_key_copied(&self) -> Result<()> {
        self.runtime
            .block_on(self.client.mark_recovery_key_copied())?;
        Ok(())
    }

    fn create_personal_workspace(&self, wrapped_key: &[u8]) -> Result<()> {
        self.runtime
            .block_on(self.client.create_personal_workspace(wrapped_key))?;
        Ok(())
    }

    fn create(&self, drive: &NewDrive) -> Result<()> {
        self.runtime.block_on(self.client.create_drive(drive))?;
        Ok(())
    }

    fn agents(&self, workspace_id: &str) -> Result<Vec<AgentRecord>> {
        Ok(self
            .runtime
            .block_on(self.client.list_agents(workspace_id))?)
    }

    fn create_agent(&self, workspace_id: &str, agent: &NewAgent) -> Result<CreatedAgent> {
        Ok(self
            .runtime
            .block_on(self.client.create_agent(workspace_id, agent))?)
    }

    fn remove_agent(&self, workspace_id: &str, agent_id: &[u8; 16]) -> Result<()> {
        Ok(self
            .runtime
            .block_on(self.client.remove_agent(workspace_id, agent_id))?)
    }

    fn create_shared_workspace(&self, name: &str) -> Result<String> {
        Ok(self
            .runtime
            .block_on(self.client.create_shared_workspace(name))?)
    }

    fn set_up_shared_workspace(&self, workspace_id: &str, sealed_key: &[u8]) -> Result<()> {
        self.runtime.block_on(
            self.client
                .set_up_shared_workspace(workspace_id, sealed_key),
        )?;
        Ok(())
    }

    fn invite(&self, workspace_id: &str, email: &str) -> Result<()> {
        Ok(self
            .runtime
            .block_on(self.client.invite(workspace_id, email))?)
    }

    fn invitations(&self) -> Result<Vec<Invitation>> {
        Ok(self.runtime.block_on(self.client.invitations())?)
    }

    fn accept_invitation(&self, workspace_id: &str) -> Result<()> {
        Ok(self
            .runtime
            .block_on(self.client.accept_invitation(workspace_id))?)
    }

    fn decline_invitation(&self, workspace_id: &str) -> Result<()> {
        Ok(self
            .runtime
            .block_on(self.client.decline_invitation(workspace_id))?)
    }

    fn seal_for_member(
        &self,
        workspace_id: &str,
        user_id: &str,
        generation: u32,
        sealed_key: &[u8],
    ) -> Result<()> {
        Ok(self.runtime.block_on(self.client.seal_for_member(
            workspace_id,
            user_id,
            generation,
            sealed_key,
        ))?)
    }
}

impl HeadDirectory for CoordinatorDirectory {
    fn head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>> {
        coordinator_head(&self.runtime, &self.client, drive_id)
    }

    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()> {
        coordinator_move_head(
            &self.runtime,
            &self.client,
            drive_id,
            expected,
            head,
            generation,
        )
    }

    fn sealed_keys(&self, drive_id: &[u8; 32]) -> Result<SealedKeys> {
        let record = self.runtime.block_on(self.client.get_drive(drive_id))?;
        Ok(SealedKeys::from(&record))
    }

    fn add_generation(&self, drive_id: &[u8; 32], generation: &NewGeneration) -> Result<()> {
        self.runtime
            .block_on(self.client.add_generation(drive_id, generation))?;
        Ok(())
    }

    fn live_sync(&self, drive_id: &[u8; 32]) -> Result<Box<dyn LiveConnection>> {
        coordinator_live_sync(&self.client, drive_id)
    }

    fn workspace(&self, workspace_id: &str) -> Result<WorkspaceRecord> {
        self.runtime
            .block_on(self.client.list_workspaces())?
            .workspaces
            .into_iter()
            .find(|w| w.workspace_id == workspace_id)
            .ok_or_else(|| {
                CoordinatorError::WorkspaceNotFound(format!(
                    "you have no Workspace with ID {workspace_id}"
                ))
                .into()
            })
    }

    fn add_workspace_generation(
        &self,
        workspace_id: &str,
        generation: &NewWorkspaceGeneration,
    ) -> Result<()> {
        self.runtime.block_on(
            self.client
                .add_workspace_generation(workspace_id, generation),
        )?;
        Ok(())
    }

    fn drives_needing_generation(&self, workspace_id: &str) -> Result<Vec<[u8; 32]>> {
        Ok(needing_generation(
            &self.runtime.block_on(self.client.list_drives())?.drives,
            workspace_id,
        ))
    }
}

/// The IDs of the Drives among `drives` of `workspace_id` that need a new Drive Key
/// Generation.
pub(crate) fn needing_generation(drives: &[DriveRecord], workspace_id: &str) -> Vec<[u8; 32]> {
    drives
        .iter()
        .filter(|d| d.workspace_id == workspace_id && d.needs_generation)
        .map(|d| d.drive_id)
        .collect()
}

/// A Drive's Head through `client`, a person's or an Agent's.
pub(crate) fn coordinator_head(
    runtime: &tokio::runtime::Runtime,
    client: &CoordinatorClient,
    drive_id: &[u8; 32],
) -> Result<Option<Head>> {
    Ok(runtime.block_on(client.drive_head(drive_id))?)
}

/// Moves a Drive's Head through `client`, a person's or an Agent's.
pub(crate) fn coordinator_move_head(
    runtime: &tokio::runtime::Runtime,
    client: &CoordinatorClient,
    drive_id: &[u8; 32],
    expected: Option<Head>,
    head: Head,
    generation: u32,
) -> Result<()> {
    Ok(runtime.block_on(client.move_head(drive_id, expected, head, generation))?)
}

/// Opens Live Sync through `client`, a person's or an Agent's.
pub(crate) fn coordinator_live_sync(
    client: &CoordinatorClient,
    drive_id: &[u8; 32],
) -> Result<Box<dyn LiveConnection>> {
    // A runtime of its own, so a connection waiting for its next word holds up no other
    // call.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting Live Sync")?;
    let live = runtime.block_on(client.live_sync(drive_id))?;
    Ok(Box::new(CoordinatorLive { runtime, live }))
}

/// Live Sync through the Coordinator, on its own runtime.
struct CoordinatorLive {
    runtime: tokio::runtime::Runtime,
    live: LiveSync,
}

impl LiveConnection for CoordinatorLive {
    fn next(&mut self, wait: Duration) -> Result<Option<Heard>> {
        Ok(self.runtime.block_on(self.live.next(wait))?)
    }

    fn ask_current(&mut self) -> Result<()> {
        Ok(self.runtime.block_on(self.live.ask_current())?)
    }
}

/// Drives' Heads, through the Coordinator: the [`HeadStore`] a mount's Committer, or a seed,
/// moves them with. `P` is a reference or a pointer to a [`HeadDirectory`]. When a Head move
/// is refused because the Drive has a newer Drive Key Generation, it opens the newest keys
/// with its [`KeyOpener`].
pub struct DriveHeads<P> {
    directory: P,
    opener: KeyOpener,
}

impl<P> DriveHeads<P>
where
    P: std::ops::Deref + Send + Sync,
    P::Target: HeadDirectory,
{
    /// The Heads `directory` keeps, for Drives whose keys `opener` opens.
    pub fn new(directory: P, opener: KeyOpener) -> Self {
        Self { directory, opener }
    }
}

impl<P> HeadStore for DriveHeads<P>
where
    P: std::ops::Deref + Send + Sync,
    P::Target: HeadDirectory,
{
    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> slashfs_core::Result<()> {
        self.directory
            .move_head(drive_id, expected, head, generation)
            .map_err(|e| match e.downcast_ref::<CoordinatorError>() {
                Some(CoordinatorError::HeadMoved { current }) => {
                    slashfs_core::Error::HeadMoved { current: *current }
                }
                Some(CoordinatorError::ReadOnly(_)) => slashfs_core::Error::ReadOnly,
                Some(CoordinatorError::OldGeneration(_)) => slashfs_core::Error::OldGeneration,
                _ => slashfs_core::Error::Coordinator(e.into()),
            })
    }

    fn newest_keys(&self, drive_id: &[u8; 32]) -> slashfs_core::Result<DriveKeys> {
        generations::newest(&*self.directory, &self.opener, drive_id)
            .map_err(|e| slashfs_core::Error::Coordinator(e.into()))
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

/// One of the user's Drives, or an Agent's, unwrapped.
#[derive(Debug, Clone)]
pub struct NamedDrive {
    /// The Drive's name.
    pub name: String,
    /// Its ID and Drive Key.
    pub drive: Drive,
    /// Its Head, or `None` before its first Commit.
    pub head: Option<Head>,
    /// The Workspace it belongs to.
    pub workspace_id: String,
    /// The Drive Key Generation its key is.
    pub generation: u32,
    /// What the caller may do with it: a Member always reads and writes, and a read-only
    /// Agent's mount is read-only.
    pub access: DriveAccess,
    /// What opens its keys at later Drive Key Generations, on this device.
    pub opener: KeyOpener,
    /// Who opened it: a person's Clerk user ID, or `agent_` and an Agent's ID in hex. Its
    /// mount folder is under this account's ([`crate::mount::default_mountpoint`]).
    pub account_id: String,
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
    /// The name is a Drive's in several of the user's shared Workspaces, and in none in their
    /// personal one, so it doesn't say which Drive.
    #[error(
        "{name:?} is a Drive in several of your Workspaces ({}); name one with `--workspace`",
        workspaces.join(", ")
    )]
    NameInSeveralWorkspaces {
        /// The name the user gave.
        name: String,
        /// The Workspaces with a Drive of that name: a shared one's name, or its ID.
        workspaces: Vec<String>,
    },
    /// The account has Drives this Mac's Master Key, or lack of one, does not open: the
    /// user must enter their Recovery Key first.
    #[error("{why}; run `slashfs recover` and enter your Recovery Key")]
    NeedsRecoveryKey {
        /// Why, in English, for the CLI.
        why: String,
    },
    /// The account is not set up, so a Recovery Key has nothing to open.
    #[error(
        "your account has no Drives yet, so there is nothing to recover; run `slashfs init` \
         to set slashfs up"
    )]
    NothingToRecover,
    /// The Recovery Key is valid but does not open the account's personal Workspace, so it
    /// belongs to another Master Key. Nothing was saved.
    #[error("this Recovery Key does not open your Drives; check that it is yours and try again")]
    WrongRecoveryKey,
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

/// The generation a new Workspace's Workspace Key, and a new Drive's Drive Key, start at.
pub(crate) const FIRST_GENERATION: u32 = 1;

/// A Workspace whose Workspace Key this Mac has opened.
pub(crate) struct OpenWorkspace {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) personal: bool,
    pub(crate) admin: bool,
    /// The generation of its newest Workspace Key, from 1.
    pub(crate) generation: u32,
    /// Every generation of its Workspace Key, which the newest opens (ADR-0017).
    pub(crate) keys: WorkspaceKeys,
}

impl OpenWorkspace {
    /// What the Workspace's Drive Keys are bound to, at Drive Key Generation `generation`.
    fn at(&self, generation: u32) -> KeyBinding<'_> {
        KeyBinding {
            workspace_id: &self.id,
            generation,
        }
    }

    /// The Workspace's newest Workspace Key.
    pub(crate) fn key(&self) -> &WorkspaceKey {
        self.keys.newest()
    }

    /// What opens the keys of the Workspace's Drives on this Mac. `master` fetches a shared
    /// Workspace's newer Workspace Keys.
    fn opener(&self, master: &Arc<MasterKey>) -> KeyOpener {
        let master = (!self.personal).then(|| Arc::clone(master));
        KeyOpener::member(&self.id, self.keys.clone(), master)
    }

    /// The Workspace as a front end shows it.
    pub(crate) fn summary(&self) -> Workspace {
        Workspace {
            id: self.id.clone(),
            name: self.name.clone(),
            personal: self.personal,
            admin: self.admin,
        }
    }
}

/// The account's Workspaces and Drives that `master` opens, and how many Drives it does not.
pub(crate) struct Unlocked {
    /// The account's Clerk user ID.
    pub(crate) user_id: String,
    /// The account's Master Key, which opens a shared Workspace's newer Workspace Keys.
    master: Arc<MasterKey>,
    /// The personal Workspace, if it is set up and `master` opens its Workspace Key.
    pub(crate) personal: Option<OpenWorkspace>,
    /// The shared Workspaces whose Workspace Key, sealed to the account, `master` opens.
    pub(crate) shared: Vec<OpenWorkspace>,
    pub(crate) drives: Vec<NamedDrive>,
    pub(crate) unopened: usize,
}

impl Unlocked {
    pub(crate) fn new(master: &MasterKey, listing: Listing) -> Self {
        let master = Arc::new(MasterKey::from_bytes(master.to_bytes()));
        let mut personal = None;
        let mut shared = Vec::new();
        for w in &listing.workspaces {
            let Some(key) = &w.key else { continue };
            // The personal Workspace's key is wrapped under the Master Key, and a shared
            // one's is sealed to the account's key pair, which the Master Key gives. Each
            // opens only for its own Workspace ID, so the Coordinator can't swap them. A
            // shared one's newest opens its earlier ones.
            let opened = if w.personal {
                if w.workspace_id != listing.user_id {
                    continue;
                }
                master
                    .unwrap_workspace_key(&w.workspace_id, key)
                    .map(WorkspaceKeys::first)
            } else {
                master
                    .open_workspace_key(&w.workspace_id, w.generation, key)
                    .and_then(|newest| {
                        WorkspaceKeys::open(&w.workspace_id, w.generation, newest, &w.previous_keys)
                    })
            };
            let Ok(keys) = opened else { continue };
            let open = OpenWorkspace {
                id: w.workspace_id.clone(),
                name: w.name.clone(),
                personal: w.personal,
                admin: w.admin,
                generation: w.generation,
                keys,
            };
            if w.personal {
                personal = Some(open);
            } else {
                shared.push(open);
            }
        }
        // A shared Workspace no Admin has sealed the key to this account for yet. Its Drives
        // wait for that; the Recovery Key wouldn't open them.
        let waiting = |id: &str| {
            listing
                .workspaces
                .iter()
                .any(|w| !w.personal && w.key.is_none() && w.workspace_id == id)
        };
        let mut drives = Vec::with_capacity(listing.drives.len());
        let mut unopened = 0;
        for record in &listing.drives {
            // Each Drive Key unwraps only under its own Workspace's key, for its own Drive ID
            // and generation, so the Coordinator can't swap one Drive's key for another's.
            // The older generations open under the newest.
            let opened = personal
                .iter()
                .chain(&shared)
                .find(|w| w.id == record.workspace_id)
                .and_then(|w| {
                    let opener = w.opener(&master);
                    let opened = opener
                        .open(&record.drive_id, &SealedKeys::from(record))
                        .ok()?;
                    Some((opener, opened))
                });
            match opened {
                Some((opener, opened)) => drives.push(NamedDrive {
                    name: opened.name,
                    drive: Drive {
                        id: record.drive_id,
                        keys: opened.keys,
                    },
                    head: record.head,
                    workspace_id: record.workspace_id.clone(),
                    generation: record.generation,
                    access: DriveAccess::ReadWrite,
                    opener,
                    account_id: listing.user_id.clone(),
                }),
                None if waiting(&record.workspace_id) => {}
                None => unopened += 1,
            }
        }
        Self {
            user_id: listing.user_id.clone(),
            master,
            personal,
            shared,
            drives,
            unopened,
        }
    }

    fn names(&self) -> Vec<String> {
        self.drives.iter().map(|d| d.name.clone()).collect()
    }

    /// Every Workspace this Mac opens, the personal one first.
    pub(crate) fn workspaces(&self) -> Vec<Workspace> {
        self.personal
            .iter()
            .chain(&self.shared)
            .map(OpenWorkspace::summary)
            .collect()
    }

    /// What a person calls the Workspace `workspace_id`: a shared one's name, or its ID.
    fn label(&self, workspace_id: &str) -> String {
        self.workspace(workspace_id)
            .and_then(|w| w.name.clone())
            .unwrap_or_else(|| workspace_id.to_string())
    }

    /// The Workspace `workspace_id`, if this Mac opens it.
    pub(crate) fn workspace(&self, workspace_id: &str) -> Option<&OpenWorkspace> {
        self.personal
            .iter()
            .chain(&self.shared)
            .find(|w| w.id == workspace_id)
    }
}

/// Tells the user to enter their Recovery Key, for `why`.
fn run_recover(why: &str) -> anyhow::Error {
    DriveError::NeedsRecoveryKey {
        why: why.to_string(),
    }
    .into()
}

/// Sets up the account of `user_id` at the Coordinator with `master`: its public key, then its
/// personal Workspace with a new Workspace Key, at the first generation (ADR-0016).
///
/// The public key goes first. It claims the account for this Master Key, so a second Mac
/// setting up the same account at once is told to recover before it makes a Workspace.
fn set_up_account(
    directory: &dyn DriveDirectory,
    master: &MasterKey,
    user_id: &str,
) -> Result<OpenWorkspace> {
    let public_key = master.account_public_key();
    if let Err(e) = directory.set_account_key(&public_key) {
        if let Some(CoordinatorError::AccountKeyExists(_)) = e.downcast_ref() {
            return Err(run_recover(
                "your account was set up on another Mac, with another Master Key",
            ));
        }
        return Err(e.context("setting up your account"));
    }
    let workspace = OpenWorkspace {
        id: user_id.to_string(),
        name: None,
        personal: true,
        admin: true,
        generation: FIRST_GENERATION,
        keys: WorkspaceKeys::first(WorkspaceKey::generate()),
    };
    let wrapped = master.wrap_workspace_key(&workspace.id, workspace.key())?;
    directory
        .create_personal_workspace(&wrapped)
        .context("setting up your personal Workspace")?;
    Ok(workspace)
}

/// Sets slashfs up on this Mac if needed, and makes a Drive called `name` in the user's
/// personal Workspace.
///
/// The first time, it makes the Master Key, keeps it in the secret store, and sets the
/// account up at the Coordinator: its public key and its personal Workspace.
///
/// # Errors
///
/// Returns an error if the name is not valid or already used, if the account is set up but
/// this Mac has no Master Key that opens it (the user should run `slashfs recover`), or if
/// the Coordinator or the secret store fails.
pub fn init(directory: &dyn DriveDirectory, keys: &MasterKeys, name: &str) -> Result<NamedDrive> {
    check_name(name)?;
    let listing = directory.list()?;
    let user_id = listing.user_id.clone();
    let set_up = listing.personal().is_some();
    let (master, made_here) = match keys.load(&user_id)? {
        Some(master) => (master, false),
        None if !set_up => {
            // Kept before the account is set up, so a Workspace never exists without its
            // key. If setting up fails, the retry finds this key and carries on with it.
            let master = MasterKey::generate();
            keys.save(&user_id, &master)?;
            (master, true)
        }
        None => {
            return Err(run_recover(
                "your account is already set up, and this Mac has no Master Key to open it",
            ));
        }
    };

    let unlocked = Unlocked::new(&master, listing);
    let set_up_here;
    let workspace = match unlocked.personal {
        Some(ref workspace) => workspace,
        None if set_up => {
            return Err(run_recover(
                "the Master Key on this Mac does not open your account's Drives",
            ));
        }
        None => {
            set_up_here = match set_up_account(directory, &master, &user_id) {
                Ok(workspace) => workspace,
                Err(e) => {
                    if made_here && e.downcast_ref::<DriveError>().is_some() {
                        // Another Mac's Master Key won, so the one made here opens nothing.
                        keys.delete(&user_id)?;
                    }
                    return Err(e);
                }
            };
            &set_up_here
        }
    };
    make_drive(directory, &unlocked, workspace, name)
}

/// Makes a Drive called `name` in the Workspace `workspace_id`, personal or shared, which
/// this Mac must open. Every Member of a shared Workspace can make its Drives. The account
/// must be set up first, with [`init`].
///
/// # Errors
///
/// Returns an error if the name is not valid or already used by one of the account's
/// Drives, [`WorkspaceError::NoSuchWorkspace`] if this Mac opens no Workspace with that ID,
/// or an error if the Coordinator or the secret store fails.
pub fn create(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    workspace_id: &str,
    name: &str,
) -> Result<NamedDrive> {
    check_name(name)?;
    let unlocked = unlock(directory, keys)?;
    let workspace = unlocked
        .workspace(workspace_id)
        .ok_or(WorkspaceError::NoSuchWorkspace)?;
    make_drive(directory, &unlocked, workspace, name)
}

/// Makes a Drive called `name` in `workspace`, unless one of the account's Drives has that
/// name already, so the Member who makes it never has two.
fn make_drive(
    directory: &dyn DriveDirectory,
    unlocked: &Unlocked,
    workspace: &OpenWorkspace,
    name: &str,
) -> Result<NamedDrive> {
    if unlocked.drives.iter().any(|d| d.name == name) {
        return Err(DriveError::NameTaken(name.to_string()).into());
    }
    // A new Drive starts at the first Drive Key Generation, wrapped under the Workspace's
    // newest Workspace Key, whose generation it names.
    let drive = Drive::generate();
    let wrapped = workspace.key().wrap_drive_key(
        &workspace.at(FIRST_GENERATION),
        &drive.id,
        drive.keys.newest(),
        name,
    )?;
    directory
        .create(&NewDrive {
            workspace_id: workspace.id.clone(),
            drive_id: drive.id,
            generation: workspace.generation,
            wrapped_key: wrapped,
        })
        .with_context(|| format!("making Drive {name:?}"))?;
    Ok(NamedDrive {
        name: name.to_string(),
        drive,
        head: None,
        workspace_id: workspace.id.clone(),
        generation: FIRST_GENERATION,
        access: DriveAccess::ReadWrite,
        opener: workspace.opener(&unlocked.master),
        account_id: unlocked.user_id.clone(),
    })
}

/// Puts the Master Key that `recovery_key` spells, as the 24 words or the code, on this
/// Mac, once it is shown to open the account's personal Workspace. Returns the Drives it
/// opens. Nothing is stored before that check passes.
///
/// # Errors
///
/// Returns a [`RecoveryKeyError`](crate::recovery::RecoveryKeyError) if the text is not a
/// Recovery Key,
/// [`DriveError::NothingToRecover`] if the account is not set up, and
/// [`DriveError::WrongRecoveryKey`] if the key does not open its personal Workspace.
/// Nothing is saved then.
pub fn recover(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    recovery_key: &str,
) -> Result<DriveList> {
    let master = RecoveryKey::parse(recovery_key)?;
    let listing = directory.list()?;
    let user_id = listing.user_id.clone();
    if listing.personal().is_none() {
        return Err(DriveError::NothingToRecover.into());
    }
    let can_create_workspaces = listing.can_create_workspaces;
    let unlocked = Unlocked::new(&master, listing);
    if unlocked.personal.is_none() {
        return Err(DriveError::WrongRecoveryKey.into());
    }
    keys.save(&user_id, &master)?;
    Ok(DriveList::new(unlocked, can_create_workspaces))
}

/// The user's Drive called `name`, with its Drive Key and Head.
///
/// # Errors
///
/// Returns an error saying what to do if this Mac has no Master Key, the user has no
/// Drive of that name, or the Coordinator or the secret store fails.
pub fn open(directory: &dyn DriveDirectory, keys: &MasterKeys, name: &str) -> Result<NamedDrive> {
    open_in(directory, keys, None, name)
}

/// The user's Drive called `name`, as [`open`] finds it, in the Workspace `workspace` if it
/// is given: a Workspace ID, or a shared Workspace's name.
///
/// Drive names are unique only among the Drives of the Member who made one, so two of the
/// account's Drives can share a name. The one in the personal Workspace then has the name.
/// Without one there, a name in two or more shared Workspaces is refused until `workspace`
/// says which.
///
/// # Errors
///
/// Returns [`WorkspaceError::NoSuchWorkspace`] if this Mac opens no Workspace `workspace`
/// names, [`DriveError::NameInSeveralWorkspaces`] if the name is in several shared
/// Workspaces, or the errors of [`open`].
pub fn open_in(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    workspace: Option<&str>,
    name: &str,
) -> Result<NamedDrive> {
    let mut unlocked = unlock(directory, keys)?;
    let within = match workspace {
        None => None,
        Some(wanted) => {
            let ids: Vec<String> = unlocked
                .workspaces()
                .into_iter()
                .filter(|w| w.id == wanted || (!w.personal && w.name.as_deref() == Some(wanted)))
                .map(|w| w.id)
                .collect();
            if ids.is_empty() {
                return Err(WorkspaceError::NoSuchWorkspace.into());
            }
            Some(ids)
        }
    };
    let found: Vec<usize> = unlocked
        .drives
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            d.name == name
                && within
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&d.workspace_id))
        })
        .map(|(i, _)| i)
        .collect();
    let personal = found
        .iter()
        .copied()
        .find(|&i| unlocked.drives[i].workspace_id == unlocked.user_id);
    match (personal, found.as_slice()) {
        (Some(i), _) | (None, &[i]) => return Ok(unlocked.drives.swap_remove(i)),
        (None, []) => {}
        (None, several) => {
            let mut workspaces: Vec<String> = several
                .iter()
                .map(|&i| unlocked.label(&unlocked.drives[i].workspace_id))
                .collect();
            workspaces.sort();
            workspaces.dedup();
            return Err(DriveError::NameInSeveralWorkspaces {
                name: name.to_string(),
                workspaces,
            }
            .into());
        }
    }
    if let Some(wanted) = workspace {
        bail!("you have no Drive named {name:?} in {wanted}");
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
    /// Master Key yet, which needs the Recovery Key. The Drives of a shared Workspace whose
    /// key no Admin has sealed to the account yet are not counted.
    pub unopened: usize,
    /// The Workspaces this Mac opens, the personal one first. A front end groups the Drives
    /// by them once there is a shared one.
    pub workspaces: Vec<Workspace>,
    /// Whether Clerk lets the account make shared Workspaces. The alpha turns this off.
    pub can_create_workspaces: bool,
    /// The invitations to shared Workspaces waiting for the account, from [`list`]. Empty
    /// from the other calls that list the Drives, and when they can't be read.
    pub invitations: Vec<workspaces::Invitation>,
}

impl DriveList {
    fn new(unlocked: Unlocked, can_create_workspaces: bool) -> Self {
        Self {
            workspaces: unlocked.workspaces(),
            drives: unlocked.drives,
            unopened: unlocked.unopened,
            can_create_workspaces,
            invitations: Vec::new(),
        }
    }
}

/// Every Drive on the account, unwrapped with this Mac's Master Key where it can be, and the
/// invitations waiting for the account. Unlike [`open`], a Mac with no Master Key is not an
/// error: it opens none of them. Neither is failing to read the invitations, which then are
/// none, so the Drives still list and mount.
///
/// For each shared Workspace the account is an Admin of, it first seals the Workspace Key to
/// every Member who joined and waits for it (ADR-0022).
///
/// # Errors
///
/// Returns an error if the Coordinator or the secret store fails.
pub fn list(directory: &dyn DriveDirectory, keys: &MasterKeys) -> Result<DriveList> {
    let mut list = list_for_account(directory, keys)?.1;
    list.invitations = workspaces::invitations(directory).unwrap_or_else(|error| {
        tracing::warn!(
            error = format!("{error:#}"),
            "could not read the invitations waiting; listing the Drives without them"
        );
        Vec::new()
    });
    Ok(list)
}

/// [`list`], with the Clerk user ID of the account the Drives were listed for.
pub(crate) fn list_for_account(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
) -> Result<(String, DriveList)> {
    let listing = directory.list()?;
    let user_id = listing.user_id.clone();
    let can_create_workspaces = listing.can_create_workspaces;
    let Some(master) = keys.load(&user_id)? else {
        let unopened = listing.drives.len();
        return Ok((
            user_id,
            DriveList {
                drives: Vec::new(),
                unopened,
                workspaces: Vec::new(),
                can_create_workspaces,
                invitations: Vec::new(),
            },
        ));
    };
    let joined = workspaces::joined(&listing);
    let unlocked = Unlocked::new(&master, listing);
    workspaces::seal_for_joined(directory, &unlocked, &joined);
    Ok((user_id, DriveList::new(unlocked, can_create_workspaces)))
}

/// The account's Workspaces and Drives that this Mac's Master Key opens.
pub(crate) fn unlock(directory: &dyn DriveDirectory, keys: &MasterKeys) -> Result<Unlocked> {
    let listing = directory.list()?;
    let Some(master) = keys.load(&listing.user_id)? else {
        if listing.personal().is_none() {
            bail!("slashfs is not set up yet; run `slashfs init` to make your first Drive");
        }
        return Err(run_recover(
            "this Mac has no Master Key to open your Drives",
        ));
    };
    Ok(Unlocked::new(&master, listing))
}
