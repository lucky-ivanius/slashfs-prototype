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
use crate::reference::{self, Candidate, Kind, ReferenceError};
use crate::secrets::SecretStore;
use crate::sign_in;
use crate::workspaces::{self, PERSONAL_SLUG, Workspace, WorkspaceError};

pub const DEFAULT_DRIVE_NAME: &str = "Drive";

const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub user_id: String,
    pub workspaces: Vec<WorkspaceRecord>,
    pub drives: Vec<DriveRecord>,
    pub can_create_workspaces: bool,
}

impl Listing {
    #[must_use]
    pub fn personal(&self) -> Option<&WorkspaceRecord> {
        self.workspaces
            .iter()
            .find(|w| w.personal && w.workspace_id == self.user_id)
    }
}

pub trait HeadDirectory: Send + Sync {
    fn head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>>;
    /// Moves a Drive's Head from `expected` to `head` by compare-and-swap. Fails with
    /// [`CoordinatorError::HeadMoved`] if the Head is no longer `expected`
    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()>;
    fn sealed_keys(&self, drive_id: &[u8; 32]) -> Result<SealedKeys>;
    /// Fails with [`CoordinatorError::OldGeneration`] if another app made it first, and always for
    /// an Agent
    fn add_generation(&self, drive_id: &[u8; 32], generation: &NewGeneration) -> Result<()>;
    /// Opens Live Sync: the connection says what the Head is now, then each Head move in order
    fn live_sync(&self, drive_id: &[u8; 32]) -> Result<Box<dyn LiveConnection>>;
    fn workspace(&self, workspace_id: &str) -> Result<WorkspaceRecord> {
        let _ = workspace_id;
        bail!("an Agent has no Workspace Key")
    }
    fn add_workspace_generation(
        &self,
        workspace_id: &str,
        generation: &NewWorkspaceGeneration,
    ) -> Result<()> {
        let _ = (workspace_id, generation);
        bail!("an Agent can't make a Workspace Key")
    }
    fn drives_needing_generation(&self, workspace_id: &str) -> Result<Vec<[u8; 32]>> {
        let _ = workspace_id;
        Ok(Vec::new())
    }
}

pub trait DriveDirectory: HeadDirectory {
    fn list(&self) -> Result<Listing>;
    /// Fails with [`CoordinatorError::AccountKeyExists`] if the account has another key
    fn set_account_key(&self, public_key: &[u8; 32]) -> Result<()>;
    fn account(&self) -> Result<AccountRecord>;
    fn record_device(&self, device: &DeviceId) -> Result<()>;
    fn mark_recovery_key_copied(&self) -> Result<()>;
    fn create_personal_workspace(&self, wrapped_key: &[u8]) -> Result<()>;
    fn create(&self, drive: &NewDrive) -> Result<()>;
    fn agents(&self, workspace_id: &str) -> Result<Vec<AgentRecord>>;
    /// The returned Clerk API key is the only time the Coordinator shows it
    fn create_agent(&self, workspace_id: &str, agent: &NewAgent) -> Result<CreatedAgent>;
    fn remove_agent(&self, workspace_id: &str, agent_id: &[u8; 16]) -> Result<()>;
    fn create_shared_workspace(&self, name: &str) -> Result<String>;
    fn set_up_shared_workspace(&self, workspace_id: &str, sealed_key: &[u8]) -> Result<()>;
    fn invite(&self, workspace_id: &str, email: &str) -> Result<()>;
    fn invitations(&self) -> Result<Vec<Invitation>>;
    fn decline_invitation(&self, workspace_id: &str) -> Result<()>;
    fn seal_for_member(
        &self,
        workspace_id: &str,
        user_id: &str,
        generation: u32,
        sealed_key: &[u8],
    ) -> Result<()>;
}

pub trait LiveConnection: Send {
    /// Waits up to `wait` for the next word. `Ok(None)` if nothing came, an error once the
    /// connection is lost
    fn next(&mut self, wait: Duration) -> Result<Option<Heard>>;
    /// Asks what the Head is now. The answer comes from [`next`](Self::next), after everything said
    /// before it
    fn ask_current(&mut self) -> Result<()>;
}

pub struct CoordinatorDirectory {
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
    pub fn connect(services: &Services, secrets: Arc<dyn SecretStore>) -> Result<Self> {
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

pub(crate) fn needing_generation(drives: &[DriveRecord], workspace_id: &str) -> Vec<[u8; 32]> {
    drives
        .iter()
        .filter(|d| d.workspace_id == workspace_id && d.needs_generation)
        .map(|d| d.drive_id)
        .collect()
}

pub(crate) fn coordinator_head(
    runtime: &tokio::runtime::Runtime,
    client: &CoordinatorClient,
    drive_id: &[u8; 32],
) -> Result<Option<Head>> {
    Ok(runtime.block_on(client.drive_head(drive_id))?)
}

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

pub(crate) fn coordinator_live_sync(
    client: &CoordinatorClient,
    drive_id: &[u8; 32],
) -> Result<Box<dyn LiveConnection>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("starting Live Sync")?;
    let live = runtime.block_on(client.live_sync(drive_id))?;
    Ok(Box::new(CoordinatorLive { runtime, live }))
}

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

/// The [`HeadStore`] a mount's Committer moves Heads with. When the Drive has a newer Drive Key
/// Generation, it opens the newest keys with its [`KeyOpener`]
pub struct DriveHeads<P> {
    directory: P,
    opener: KeyOpener,
}

impl<P> DriveHeads<P>
where
    P: std::ops::Deref + Send + Sync,
    P::Target: HeadDirectory,
{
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

pub fn signed_in(
    network: Network,
    secrets: Arc<dyn SecretStore>,
) -> Result<(CoordinatorDirectory, MasterKeys)> {
    let services = Services::for_network(network)?;
    let directory = CoordinatorDirectory::connect(&services, Arc::clone(&secrets))
        .with_context(|| format!("signing in to {}", network.label()))?;
    Ok((directory, MasterKeys::for_app(&services.clerk, secrets)))
}

#[derive(Debug, Clone)]
pub struct NamedDrive {
    pub name: String,
    pub drive: Drive,
    pub head: Option<Head>,
    pub workspace_id: String,
    pub generation: u32,
    pub access: DriveAccess,
    pub opener: KeyOpener,
    pub account_id: String,
}

impl NamedDrive {
    /// The Drive ID in hex, as Drives are named and shown
    #[must_use]
    pub fn hex_id(&self) -> String {
        crate::hex(&self.drive.id)
    }

    /// The Slug made from the Drive's name, if it has one
    #[must_use]
    pub fn slug(&self) -> Option<String> {
        reference::slug(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DriveError {
    #[error("{name:?} can't be a Drive name: {problem}")]
    InvalidName { name: String, problem: NameProblem },
    /// Only for a name with no Slug. A name with one is refused by its Slug
    #[error("this Workspace already has a Drive named {0:?}")]
    NameTaken(String),
    #[error(
        "this Workspace already has a Drive with the Slug {slug:?}, {drive_id}; choose a name \
         that makes another Slug"
    )]
    SlugTaken { slug: String, drive_id: String },
    #[error("{why}; run `slashfs recovery-key restore` and enter your Recovery Key")]
    NeedsRecoveryKey { why: String },
    #[error(
        "your account has no Drives yet, so there is nothing to recover; run \
         `slashfs drives create <name>` to set slashfs up"
    )]
    NothingToRecover,
    #[error("this Recovery Key does not open your Drives; check that it is yours and try again")]
    WrongRecoveryKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NameProblem {
    #[error("it is empty")]
    Empty,
    #[error("it is longer than {MAX_NAME_CHARS} characters")]
    TooLong,
    #[error("it has a `/` in it")]
    Slash,
    #[error("it starts with `.`")]
    LeadingDot,
    #[error("it starts or ends with a space")]
    EdgeSpace,
    #[error("it has a control character in it")]
    ControlCharacter,
}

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

pub(crate) const FIRST_GENERATION: u32 = 1;

pub(crate) struct OpenWorkspace {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) personal: bool,
    pub(crate) admin: bool,
    pub(crate) generation: u32,
    pub(crate) keys: WorkspaceKeys,
}

impl OpenWorkspace {
    fn at(&self, generation: u32) -> KeyBinding<'_> {
        KeyBinding {
            workspace_id: &self.id,
            generation,
        }
    }

    pub(crate) fn key(&self) -> &WorkspaceKey {
        self.keys.newest()
    }

    fn opener(&self, master: &Arc<MasterKey>) -> KeyOpener {
        let master = (!self.personal).then(|| Arc::clone(master));
        KeyOpener::member(&self.id, self.keys.clone(), master)
    }

    pub(crate) fn summary(&self) -> Workspace {
        Workspace {
            id: self.id.clone(),
            name: self.name.clone(),
            personal: self.personal,
            admin: self.admin,
        }
    }
}

pub(crate) struct Unlocked {
    pub(crate) user_id: String,
    master: Arc<MasterKey>,
    pub(crate) personal: Option<OpenWorkspace>,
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
        let waiting = |id: &str| {
            listing
                .workspaces
                .iter()
                .any(|w| !w.personal && w.key.is_none() && w.workspace_id == id)
        };
        let mut drives = Vec::with_capacity(listing.drives.len());
        let mut unopened = 0;
        for record in &listing.drives {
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

    pub(crate) fn workspaces(&self) -> Vec<Workspace> {
        self.personal
            .iter()
            .chain(&self.shared)
            .map(OpenWorkspace::summary)
            .collect()
    }

    pub(crate) fn workspace(&self, workspace_id: &str) -> Option<&OpenWorkspace> {
        self.personal
            .iter()
            .chain(&self.shared)
            .find(|w| w.id == workspace_id)
    }

    /// The ID of the Workspace `workspace` names, or of the personal Workspace without it
    fn scope(&self, workspace: Option<&str>) -> Result<String, ReferenceError> {
        match workspace {
            None => Ok(self.user_id.clone()),
            Some(reference) => Ok(workspaces::resolve(&self.workspaces(), reference)?
                .id
                .clone()),
        }
    }
}

/// What a Drive reference may name among `drives`: each by its ID, and those `slug_in` says by
/// their Slug too
pub(crate) fn candidates(
    drives: &[NamedDrive],
    slug_in: impl Fn(&NamedDrive) -> bool,
) -> Vec<Candidate> {
    drives
        .iter()
        .map(|d| Candidate {
            id: d.hex_id(),
            slug: if slug_in(d) { d.slug() } else { None },
        })
        .collect()
}

fn run_recover(why: &str) -> anyhow::Error {
    DriveError::NeedsRecoveryKey {
        why: why.to_string(),
    }
    .into()
}

fn set_up_account(
    directory: &dyn DriveDirectory,
    master: &MasterKey,
    user_id: &str,
) -> Result<OpenWorkspace> {
    let public_key = master.account_public_key();
    if let Err(e) = directory.set_account_key(&public_key) {
        if let Some(CoordinatorError::AccountKeyExists(_)) = e.downcast_ref() {
            return Err(run_recover(
                "your account was set up on another device, with another Master Key",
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

/// Makes a Drive in the personal Workspace. The first time, it also makes and saves the Master
/// Key and sets the account up at the Coordinator
pub fn init(directory: &dyn DriveDirectory, keys: &MasterKeys, name: &str) -> Result<NamedDrive> {
    check_name(name)?;
    let listing = directory.list()?;
    let user_id = listing.user_id.clone();
    let set_up = listing.personal().is_some();
    let (master, made_here) = match keys.load(&user_id)? {
        Some(master) => (master, false),
        None if !set_up => {
            let master = MasterKey::generate();
            keys.save(&user_id, &master)?;
            (master, true)
        }
        None => {
            return Err(run_recover(
                "your account is already set up, and this device has no Master Key to open it",
            ));
        }
    };

    let unlocked = Unlocked::new(&master, listing);
    let set_up_here;
    let workspace = match unlocked.personal {
        Some(ref workspace) => workspace,
        None if set_up => {
            return Err(run_recover(
                "the Master Key on this device does not open your account's Drives",
            ));
        }
        None => {
            set_up_here = match set_up_account(directory, &master, &user_id) {
                Ok(workspace) => workspace,
                Err(e) => {
                    if made_here && e.downcast_ref::<DriveError>().is_some() {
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

/// Makes a Drive in the Workspace `workspace` names by its ID or Slug, or in the personal
/// Workspace without it. In the personal Workspace, it sets slashfs up the first time, as
/// [`init`] does
///
/// # Errors
///
/// Fails if the name is not a Drive name, its Slug or name is taken in that Workspace, or
/// `workspace` names none of the account's Workspaces
pub fn create_in(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    workspace: Option<&str>,
    name: &str,
) -> Result<NamedDrive> {
    check_name(name)?;
    let reference = match workspace {
        None | Some(PERSONAL_SLUG) => return init(directory, keys, name),
        Some(reference) => reference,
    };
    reference::check(Kind::Workspace, reference)?;
    let unlocked = unlock(directory, keys)?;
    let id = unlocked.scope(Some(reference))?;
    if id == unlocked.user_id {
        return init(directory, keys, name);
    }
    let workspace = unlocked
        .workspace(&id)
        .ok_or(WorkspaceError::NoSuchWorkspace)?;
    make_drive(directory, &unlocked, workspace, name)
}

fn make_drive(
    directory: &dyn DriveDirectory,
    unlocked: &Unlocked,
    workspace: &OpenWorkspace,
    name: &str,
) -> Result<NamedDrive> {
    let slug = reference::slug(name);
    let taken = unlocked.drives.iter().find(|d| {
        d.workspace_id == workspace.id && (d.name == name || (slug.is_some() && d.slug() == slug))
    });
    if let Some(taken) = taken {
        return Err(match slug {
            Some(slug) => DriveError::SlugTaken {
                slug,
                drive_id: taken.hex_id(),
            },
            None => DriveError::NameTaken(name.to_string()),
        }
        .into());
    }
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

/// Puts the Master Key that `recovery_key` spells on this device. Nothing is saved unless it opens
/// the account's personal Workspace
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
    let joining = workspaces::waiting_for_key(&listing);
    let unlocked = Unlocked::new(&master, listing);
    if unlocked.personal.is_none() {
        return Err(DriveError::WrongRecoveryKey.into());
    }
    keys.save(&user_id, &master)?;
    Ok(DriveList::new(unlocked, can_create_workspaces, joining))
}

/// Opens the Drive `drive` names: its ID, a unique prefix of its ID, or its Slug. A Slug is
/// looked up in the Workspace `workspace` names by its ID or Slug, or in the personal Workspace
/// without it. An ID or a prefix is looked up in every Workspace
///
/// # Errors
///
/// A [`ReferenceError`] if `drive` or `workspace` names nothing, or more than one thing. When
/// nothing matches and some Drives don't open with this device's Master Key, it says to enter
/// the Recovery Key
pub fn open(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    workspace: Option<&str>,
    drive: &str,
) -> Result<NamedDrive> {
    reference::check(Kind::Drive, drive)?;
    let mut unlocked = unlock(directory, keys)?;
    let scope = unlocked.scope(workspace)?;
    let candidates = candidates(&unlocked.drives, |d| d.workspace_id == scope);
    match reference::resolve(Kind::Drive, drive, &candidates) {
        Ok(i) => Ok(unlocked.drives.swap_remove(i)),
        Err(e @ ReferenceError::NoMatch { .. }) if unlocked.unopened > 0 => {
            let why = format!(
                "{} of your Drives don't open with the Master Key on this device",
                unlocked.unopened
            );
            Err(anyhow::Error::from(e).context(DriveError::NeedsRecoveryKey { why }))
        }
        Err(e) => Err(e.into()),
    }
}

/// The Drives of one Workspace
#[derive(Debug, Clone)]
pub struct WorkspaceDrives {
    pub workspace: Workspace,
    pub drives: Vec<NamedDrive>,
}

/// The Drives of the Workspace `workspace` names by its ID or Slug, or of the personal
/// Workspace without it, each with its ID, Slug and name
///
/// # Errors
///
/// Fails if this device has no Master Key that opens the Workspace, or `workspace` names none
/// of the account's Workspaces
pub fn list_in(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    workspace: Option<&str>,
) -> Result<WorkspaceDrives> {
    let unlocked = unlock(directory, keys)?;
    let scope = unlocked.scope(workspace)?;
    let summary = unlocked
        .workspace(&scope)
        .map(OpenWorkspace::summary)
        .ok_or_else(|| {
            run_recover("the Master Key on this device does not open your personal Workspace")
        })?;
    let mut drives: Vec<NamedDrive> = unlocked
        .drives
        .into_iter()
        .filter(|d| d.workspace_id == scope)
        .collect();
    drives.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(WorkspaceDrives {
        workspace: summary,
        drives,
    })
}

pub fn open_by_id(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    drive_id: &[u8; 32],
) -> Result<NamedDrive> {
    let mut unlocked = unlock(directory, keys)?;
    match unlocked.drives.iter().position(|d| d.drive.id == *drive_id) {
        Some(i) => Ok(unlocked.drives.swap_remove(i)),
        None if unlocked.unopened > 0 => Err(run_recover(
            "this Drive does not open with the Master Key on this device",
        )),
        None => bail!("this Drive is not one of your Drives on this network"),
    }
}

#[derive(Debug, Clone)]
pub struct DriveList {
    pub drives: Vec<NamedDrive>,
    pub unopened: usize,
    pub workspaces: Vec<Workspace>,
    pub can_create_workspaces: bool,
    pub invitations: Vec<workspaces::Invitation>,
    pub joining: Vec<Workspace>,
}

impl DriveList {
    fn new(unlocked: Unlocked, can_create_workspaces: bool, joining: Vec<Workspace>) -> Self {
        Self {
            workspaces: unlocked.workspaces(),
            drives: unlocked.drives,
            unopened: unlocked.unopened,
            can_create_workspaces,
            invitations: Vec::new(),
            joining,
        }
    }
}

/// Every Drive this device's Master Key opens, with the invitations waiting. No Master Key and
/// unreadable invitations are not errors. As an Admin, it seals Workspace Keys to new Members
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
                joining: Vec::new(),
            },
        ));
    };
    let joined = workspaces::joined(&listing);
    let joining = workspaces::waiting_for_key(&listing);
    let unlocked = Unlocked::new(&master, listing);
    workspaces::seal_for_joined(directory, &unlocked, &joined);
    Ok((
        user_id,
        DriveList::new(unlocked, can_create_workspaces, joining),
    ))
}

pub(crate) fn unlock(directory: &dyn DriveDirectory, keys: &MasterKeys) -> Result<Unlocked> {
    let listing = directory.list()?;
    let Some(master) = keys.load(&listing.user_id)? else {
        if listing.personal().is_none() {
            bail!(
                "slashfs is not set up yet; run `slashfs drives create <name>` to make your first \
                 Drive"
            );
        }
        return Err(run_recover(
            "this device has no Master Key to open your Drives",
        ));
    };
    Ok(Unlocked::new(&master, listing))
}
