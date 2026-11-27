//! In-memory stand-ins for the Coordinator, the secret store, the record store, the mount
//! adapter and memory pressure, for tests. They let a front end, or this crate's own
//! tests, exercise sign-in, Drives and mounts with no Keychain, no network and no real
//! mount.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use anyhow::{Result, anyhow, bail};
use slashfs_core::coordinator::{
    AccountRecord, AgentDriveListing, AgentDriveRecord, AgentGrant, AgentRecord, CoordinatorError,
    CreatedAgent, DriveAccess, DriveAgent, DriveRecord, Invitation, NewAgent, NewDrive,
    NewGeneration, NewWorkspaceGeneration, WorkspaceMember, WorkspaceRecord,
};
use slashfs_core::view::{DriveView, Heard, ROOT};
use slashfs_core::{Head, Storage};

use crate::agents::AgentDirectory;
use crate::devices::DeviceId;
use crate::drives::{DriveDirectory, HeadDirectory, Listing, LiveConnection};
use crate::generations::SealedKeys;
use crate::keys::MasterKeys;
use crate::memory::{MemoryPressure, MemoryPressureSignal};
use crate::mount::{MountAdapter, MountedAt, MountedDrive, ServedMount, Serving};
use crate::records::RecordStore;
use crate::secrets::{SecretKind, SecretStore};
use crate::sign_in::{self, ClerkApp, Session};

/// The account [`FakeDirectory::default`] signs in as.
pub const TEST_USER: &str = "user_test";

/// Locks `mutex`, even if a test thread panicked while holding it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A secret store in memory, as a Keychain would keep the secrets.
#[derive(Debug, Default)]
pub struct MemorySecrets(Mutex<HashMap<(SecretKind, String), Vec<u8>>>);

impl MemorySecrets {
    /// The Master Keys this store keeps for a Clerk app nobody signs in to for real.
    #[must_use]
    pub fn master_keys(self: &Arc<Self>) -> MasterKeys {
        let app = ClerkApp {
            issuer: "https://clerk.slashfs.invalid".to_string(),
            client_id: "slashfs-test".to_string(),
        };
        MasterKeys::for_app(&app, Arc::clone(self) as Arc<dyn SecretStore>)
    }

    /// Keeps `session` as `app`'s session, as signing in would.
    ///
    /// # Panics
    ///
    /// Panics if the session can't be encoded.
    pub fn sign_in(&self, app: &ClerkApp, session: &Session) {
        sign_in::save_session(app, self, session).expect("a session encodes");
    }

    /// `app`'s session, if the store keeps one.
    ///
    /// # Panics
    ///
    /// Panics if the stored session is unreadable.
    #[must_use]
    pub fn session(&self, app: &ClerkApp) -> Option<Session> {
        sign_in::load_session(app, self).expect("the stored session is readable")
    }

    /// Deletes every secret, as when the Keychain items are deleted.
    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}

impl SecretStore for MemorySecrets {
    fn load(&self, kind: SecretKind, account: &str) -> Result<Option<Vec<u8>>> {
        Ok(lock(&self.0).get(&(kind, account.to_string())).cloned())
    }

    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()> {
        lock(&self.0).insert((kind, account.to_string()), secret.to_vec());
        Ok(())
    }

    fn delete(&self, kind: SecretKind, account: &str) -> Result<()> {
        lock(&self.0).remove(&(kind, account.to_string()));
        Ok(())
    }
}

/// One account's view of a Coordinator kept in memory: the account's public key, its
/// personal Workspace, the shared Workspaces it belongs to, their Drives and their Agents,
/// kept the way the Coordinator keeps them. [`another_account`](Self::another_account) signs
/// another account in to the same Coordinator, so tests can share Workspaces between
/// accounts, and the Coordinator refuses every account the Drives of Workspaces it isn't a
/// Member of. Its Live Sync pushes every Head move to each connection on the Drive, as the
/// Drive's Durable Object does, and can be cut off. [`as_agent`](Self::as_agent) reaches it as
/// one of its Agents. Removing an Agent marks its Drives as needing a new Drive Key
/// Generation, and Live Sync says so (ADR-0017). [`remove_in_clerk`](Self::remove_in_clerk)
/// removes a Member as Clerk's webhook does: their Live Sync connections hear they were
/// removed, and the Workspace and its Drives need a new generation. Members join by
/// invitation (ADR-0022): an Admin invites an email address, the account with it accepts,
/// and Admins then list it among the Workspace's new Members until one seals the Workspace
/// Key to it.
#[derive(Debug)]
pub struct FakeDirectory {
    user_id: String,
    coordinator: Arc<FakeCoordinator>,
    /// The devices that have opened the account's Drives, by device ID.
    devices: Mutex<HashSet<DeviceId>>,
    recovery_key_copied: AtomicBool,
    /// Records [`plant`](Self::plant) lists for this account as they are.
    planted: Mutex<Vec<DriveRecord>>,
    /// How many of the next `create` calls fail as if the Coordinator were down.
    pub failing_creates: Mutex<usize>,
    /// Whether reading the account's invitations fails as if the Coordinator were down.
    failing_invitations: AtomicBool,
}

/// What the Coordinator keeps, shared by every account signed in to it.
#[derive(Debug, Default)]
struct FakeCoordinator {
    /// Each account's email address and public key, by Clerk user ID.
    accounts: Mutex<HashMap<String, FakeAccount>>,
    workspaces: Mutex<Vec<FakeWorkspace>>,
    /// Shared with the Live Sync connections, which read the Head under the same lock as
    /// moves push it, so they hear everything in the order it happened.
    drives: Arc<Mutex<Vec<DriveRecord>>>,
    live: Arc<FakeLiveSync>,
    /// Every Workspace's Agents, shared with their [`FakeAgentDirectory`]s.
    agents: Arc<Mutex<Vec<FakeAgent>>>,
    /// Whether Clerk lets nobody make shared Workspaces, as in the alpha.
    workspaces_off: AtomicBool,
    /// How many Organizations have been made, for their IDs.
    organizations: AtomicU64,
    /// The invitations waiting, by email address in lowercase.
    invitations: Mutex<Vec<(String, Invitation)>>,
}

/// One account, as Clerk and the Coordinator keep it.
#[derive(Debug, Clone, Default)]
struct FakeAccount {
    email: Option<String>,
    public_key: Option<[u8; 32]>,
}

/// One Workspace: a personal one, or a shared one, which is a Clerk Organization.
#[derive(Debug, Clone)]
struct FakeWorkspace {
    workspace_id: String,
    personal: bool,
    name: Option<String>,
    /// The generation of its Workspace Key.
    generation: u32,
    /// Each earlier Workspace Key, under the one after it.
    previous_keys: Vec<Vec<u8>>,
    /// Whether a Member was removed since `generation` was made.
    needs_generation: bool,
    /// Whether its Workspace Key is kept. A shared Workspace's Organization exists in Clerk
    /// before that.
    set_up: bool,
    members: Vec<FakeMember>,
}

/// One Member of a Workspace, and the Workspace Key as they open it.
#[derive(Debug, Clone)]
struct FakeMember {
    user_id: String,
    admin: bool,
    /// Wrapped under their Master Key in their personal Workspace, sealed to them in a
    /// shared one. `None` until it is kept.
    key: Option<Vec<u8>>,
}

impl FakeWorkspace {
    fn member(&self, user_id: &str) -> Option<&FakeMember> {
        self.members.iter().find(|m| m.user_id == user_id)
    }

    /// The Workspace as `user_id` lists it, if they are a Member and it is set up, with the
    /// Members a new generation is to be sealed to, by their public keys in `accounts`,
    /// while it needs one.
    fn record_for(
        &self,
        user_id: &str,
        accounts: &HashMap<String, FakeAccount>,
    ) -> Option<WorkspaceRecord> {
        let member = self.member(user_id)?;
        let members = if self.needs_generation {
            self.members
                .iter()
                .filter(|m| m.key.is_some())
                .filter_map(|m| {
                    Some(WorkspaceMember {
                        user_id: m.user_id.clone(),
                        public_key: accounts.get(&m.user_id)?.public_key?,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        // Those who joined and wait for the Workspace Key, for an Admin to seal it to.
        let new_members = if member.admin && !self.personal && !self.needs_generation {
            self.members
                .iter()
                .filter(|m| m.key.is_none())
                .filter_map(|m| {
                    Some(WorkspaceMember {
                        user_id: m.user_id.clone(),
                        public_key: accounts.get(&m.user_id)?.public_key?,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        self.set_up.then(|| WorkspaceRecord {
            workspace_id: self.workspace_id.clone(),
            personal: self.personal,
            name: self.name.clone(),
            admin: member.admin,
            generation: self.generation,
            key: member.key.clone(),
            previous_keys: self.previous_keys.clone(),
            needs_generation: self.needs_generation,
            members,
            new_members,
        })
    }
}

/// One Agent as the fake keeps it: its record, its API key and its grants.
#[derive(Debug, Clone)]
struct FakeAgent {
    record: AgentRecord,
    api_key: String,
    grants: Vec<AgentGrant>,
}

/// The open Live Sync connections, and whether Live Sync is cut off.
#[derive(Debug, Default)]
struct FakeLiveSync {
    connections: Mutex<Vec<Listener>>,
    cut: AtomicBool,
    next_id: AtomicU64,
}

/// The Durable Object's end of one Live Sync connection.
#[derive(Debug)]
struct Listener {
    id: u64,
    drive_id: [u8; 32],
    /// Who connected: a Clerk user ID, or `agent` for an Agent.
    caller: String,
    tx: mpsc::Sender<Heard>,
}

impl FakeLiveSync {
    /// Tells every connection on Drive `drive_id` that its Head moved.
    fn push(&self, drive_id: &[u8; 32], head: Head) {
        self.say(drive_id, Heard::Moved(head));
    }

    /// Tells each connection of `caller` on Drive `drive_id` that they were removed, and
    /// closes it, as the Durable Object does.
    fn remove(&self, drive_id: &[u8; 32], caller: &str) {
        lock(&self.connections).retain(|listener| {
            let theirs = listener.drive_id == *drive_id && listener.caller == caller;
            if theirs {
                let _ = listener.tx.send(Heard::Removed);
            }
            !theirs
        });
    }

    /// Tells every connection on Drive `drive_id` `heard`.
    fn say(&self, drive_id: &[u8; 32], heard: Heard) {
        for listener in lock(&self.connections).iter() {
            if listener.drive_id == *drive_id {
                // A connection whose mount went has nobody to tell.
                let _ = listener.tx.send(heard);
            }
        }
    }
}

/// What Live Sync says of `drive`'s Drive Key Generation.
fn generation_heard(drive: &DriveRecord) -> Heard {
    Heard::Generation {
        generation: drive.generation,
        needed: drive.needs_generation,
    }
}

/// The refusal for a Workspace the caller is no Member of, or that isn't set up.
fn no_workspace(workspace_id: &str) -> anyhow::Error {
    CoordinatorError::WorkspaceNotFound(format!("you have no Workspace with ID {workspace_id}"))
        .into()
}

impl Default for FakeDirectory {
    fn default() -> Self {
        Self::for_user(TEST_USER)
    }
}

impl FakeDirectory {
    /// The account `user_id`, which is not set up yet: it has no public key, no personal
    /// Workspace and no Drives, on a Coordinator of its own.
    #[must_use]
    pub fn for_user(user_id: &str) -> Self {
        Self::signed_in(user_id, Arc::default())
    }

    fn signed_in(user_id: &str, coordinator: Arc<FakeCoordinator>) -> Self {
        lock(&coordinator.accounts)
            .entry(user_id.to_string())
            .or_default();
        Self {
            user_id: user_id.to_string(),
            coordinator,
            devices: Mutex::default(),
            recovery_key_copied: AtomicBool::new(false),
            planted: Mutex::default(),
            failing_creates: Mutex::new(0),
            failing_invitations: AtomicBool::new(false),
        }
    }

    /// Another account, `user_id`, whose slashfs account has the email address `email`,
    /// signed in to the same Coordinator. It is not set up yet.
    #[must_use]
    pub fn another_account(&self, user_id: &str, email: &str) -> Self {
        let other = Self::signed_in(user_id, Arc::clone(&self.coordinator));
        lock(&self.coordinator.accounts)
            .entry(user_id.to_string())
            .or_default()
            .email = Some(email.to_string());
        other
    }

    /// Makes reading the account's invitations fail as if the Coordinator were down, or work
    /// again.
    pub fn fail_invitations(&self, fail: bool) {
        self.failing_invitations.store(fail, Ordering::SeqCst);
    }

    /// Makes Clerk let nobody make shared Workspaces, as in the alpha, or let them again.
    pub fn set_workspaces_off(&self, off: bool) {
        self.coordinator.workspaces_off.store(off, Ordering::SeqCst);
    }

    /// Makes `user_id` a Member of the shared Workspace `workspace_id`, not an Admin, as
    /// Clerk's dashboard can, with no Workspace Key sealed to them.
    ///
    /// # Panics
    ///
    /// Panics if there is no such Workspace.
    pub fn add_in_clerk(&self, workspace_id: &str, user_id: &str) {
        let mut workspaces = lock(&self.coordinator.workspaces);
        let workspace = workspaces
            .iter_mut()
            .find(|w| w.workspace_id == workspace_id)
            .expect("the Workspace exists");
        workspace.members.push(FakeMember {
            user_id: user_id.to_string(),
            admin: false,
            key: None,
        });
    }

    /// Takes `user_id` out of the shared Workspace `workspace_id`, as Clerk's dashboard can,
    /// and does what the Coordinator does when Clerk's webhook says so: forgets the
    /// Workspace Key sealed to them, tells their Live Sync connections they were removed,
    /// and, if a key was sealed to them, marks the Workspace and its Drives as needing a new
    /// generation, which Live Sync tells every other mount (ADR-0017).
    ///
    /// # Panics
    ///
    /// Panics if there is no such Workspace.
    pub fn remove_in_clerk(&self, workspace_id: &str, user_id: &str) {
        let needed = {
            let mut workspaces = lock(&self.coordinator.workspaces);
            let workspace = workspaces
                .iter_mut()
                .find(|w| w.workspace_id == workspace_id)
                .expect("the Workspace exists");
            let had_key = workspace.member(user_id).is_some_and(|m| m.key.is_some());
            workspace.members.retain(|m| m.user_id != user_id);
            workspace.needs_generation |= had_key;
            workspace.needs_generation
        };
        let mut drives = lock(&self.coordinator.drives);
        for drive in drives.iter_mut().filter(|d| d.workspace_id == workspace_id) {
            self.coordinator.live.remove(&drive.drive_id, user_id);
            if needed && !drive.needs_generation {
                drive.needs_generation = true;
                self.coordinator
                    .live
                    .say(&drive.drive_id, generation_heard(drive));
            }
        }
    }

    /// The Coordinator as the Agent whose API key is `api_key` reaches it. It refuses every
    /// call once the Agent is removed, as the Coordinator does.
    #[must_use]
    pub fn as_agent(&self, api_key: &str) -> FakeAgentDirectory {
        FakeAgentDirectory {
            api_key: api_key.to_string(),
            drives: Arc::clone(&self.coordinator.drives),
            live: Arc::clone(&self.coordinator.live),
            agents: Arc::clone(&self.coordinator.agents),
        }
    }

    /// The grants of every Agent, by Agent ID, as the Drives' Durable Objects keep them.
    #[must_use]
    pub fn agent_grants(&self) -> Vec<([u8; 16], Vec<AgentGrant>)> {
        lock(&self.coordinator.agents)
            .iter()
            .map(|a| (a.record.agent_id, a.grants.clone()))
            .collect()
    }

    /// The IDs of the Workspaces the account is a Member of.
    fn reachable(&self) -> Vec<String> {
        lock(&self.coordinator.workspaces)
            .iter()
            .filter(|w| w.member(&self.user_id).is_some())
            .map(|w| w.workspace_id.clone())
            .collect()
    }

    /// The account's membership of `workspace_id`: whether it is an Admin, if it is a Member
    /// of the Workspace, which must be set up.
    fn admin_of(&self, workspace_id: &str) -> Result<bool> {
        lock(&self.coordinator.workspaces)
            .iter()
            .find(|w| w.workspace_id == workspace_id && w.set_up)
            .and_then(|w| w.member(&self.user_id).map(|m| m.admin))
            .ok_or_else(|| no_workspace(workspace_id))
    }

    /// Fails unless the account is an Admin of the set-up shared Workspace `workspace_id`.
    fn require_shared_admin(&self, workspace_id: &str) -> Result<()> {
        let personal = workspace_id == self.user_id;
        match self.admin_of(workspace_id)? {
            _ if personal => Err(no_workspace(workspace_id)),
            true => Ok(()),
            false => Err(CoordinatorError::NotAdmin("only Admins can".into()).into()),
        }
    }

    /// Every Drive the account reaches, as the Coordinator keeps it, each with the Agents a
    /// new generation is to be sealed to while it needs one, then the planted ones.
    #[must_use]
    pub fn drives(&self) -> Vec<DriveRecord> {
        let reachable = self.reachable();
        let agents = lock(&self.coordinator.agents);
        let mut drives: Vec<DriveRecord> = lock(&self.coordinator.drives)
            .iter()
            .filter(|drive| reachable.contains(&drive.workspace_id))
            .map(|drive| {
                let mut drive = drive.clone();
                if drive.needs_generation {
                    drive.agents = agents
                        .iter()
                        .filter(|a| a.grants.iter().any(|g| g.drive_id == drive.drive_id))
                        .map(|a| DriveAgent {
                            agent_id: a.record.agent_id,
                            public_key: a.record.public_key,
                        })
                        .collect();
                }
                drive
            })
            .collect();
        drives.extend(lock(&self.planted).iter().cloned());
        drives
    }

    /// The Drive `drive_id`, as [`drives`](Self::drives) lists it.
    fn drive(&self, drive_id: &[u8; 32]) -> Result<DriveRecord> {
        self.drives()
            .into_iter()
            .find(|d| d.drive_id == *drive_id)
            .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()).into())
    }

    /// The account's public key, once a Mac has stored it.
    #[must_use]
    pub fn account_key(&self) -> Option<[u8; 32]> {
        lock(&self.coordinator.accounts)
            .get(&self.user_id)
            .and_then(|a| a.public_key)
    }

    /// How many devices have opened the account's Drives.
    #[must_use]
    pub fn device_count(&self) -> usize {
        lock(&self.devices).len()
    }

    /// The account's Workspaces that are set up, as the Coordinator lists them to it.
    #[must_use]
    pub fn workspaces(&self) -> Vec<WorkspaceRecord> {
        let accounts = lock(&self.coordinator.accounts);
        lock(&self.coordinator.workspaces)
            .iter()
            .filter_map(|w| w.record_for(&self.user_id, &accounts))
            .collect()
    }

    /// Lists `record` among the account's Drives as it is, as a Coordinator that made it up
    /// or moved it would.
    pub fn plant(&self, record: DriveRecord) {
        lock(&self.planted).push(record);
    }

    /// Moves a Drive's Head as another writer's Commit would, and pushes the move over Live
    /// Sync.
    ///
    /// # Panics
    ///
    /// Panics if there is no Drive `drive_id`.
    pub fn move_behind_the_clients_back(&self, drive_id: &[u8; 32], head: Head) {
        let mut drives = lock(&self.coordinator.drives);
        let drive = drives
            .iter_mut()
            .find(|d| d.drive_id == *drive_id)
            .expect("the Coordinator has this Drive");
        drive.head = Some(head);
        self.coordinator.live.push(drive_id, head);
    }

    /// Drops every Live Sync connection, and refuses new ones until
    /// [`restore_live_sync`](Self::restore_live_sync), as when the network goes.
    pub fn cut_live_sync(&self) {
        self.coordinator.live.cut.store(true, Ordering::SeqCst);
        lock(&self.coordinator.live.connections).clear();
    }

    /// The account's email address in lowercase, where its invitations go.
    fn email(&self) -> Option<String> {
        lock(&self.coordinator.accounts)
            .get(&self.user_id)
            .and_then(|a| a.email.as_deref().map(str::to_lowercase))
    }

    /// Lets Live Sync connect again.
    pub fn restore_live_sync(&self) {
        self.coordinator.live.cut.store(false, Ordering::SeqCst);
    }
}

impl DriveDirectory for FakeDirectory {
    fn list(&self) -> Result<Listing> {
        Ok(Listing {
            user_id: self.user_id.clone(),
            workspaces: self.workspaces(),
            drives: self.drives(),
            can_create_workspaces: !self.coordinator.workspaces_off.load(Ordering::SeqCst),
        })
    }

    fn set_account_key(&self, public_key: &[u8; 32]) -> Result<()> {
        let mut accounts = lock(&self.coordinator.accounts);
        let stored = &mut accounts.entry(self.user_id.clone()).or_default().public_key;
        match *stored {
            None => *stored = Some(*public_key),
            Some(key) if key == *public_key => {}
            Some(_) => {
                return Err(CoordinatorError::AccountKeyExists("another Master Key".into()).into());
            }
        }
        Ok(())
    }

    fn account(&self) -> Result<AccountRecord> {
        Ok(AccountRecord {
            user_id: self.user_id.clone(),
            public_key: self.account_key(),
            devices: u32::try_from(self.device_count()).unwrap_or(u32::MAX),
            recovery_key_copied: self.recovery_key_copied.load(Ordering::SeqCst),
        })
    }

    fn record_device(&self, device: &DeviceId) -> Result<()> {
        lock(&self.devices).insert(*device);
        Ok(())
    }

    fn mark_recovery_key_copied(&self) -> Result<()> {
        self.recovery_key_copied.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn create_personal_workspace(&self, wrapped_key: &[u8]) -> Result<()> {
        let mut workspaces = lock(&self.coordinator.workspaces);
        match workspaces.iter().find(|w| w.workspace_id == self.user_id) {
            None => workspaces.push(FakeWorkspace {
                workspace_id: self.user_id.clone(),
                personal: true,
                name: None,
                generation: 1,
                previous_keys: Vec::new(),
                needs_generation: false,
                set_up: true,
                members: vec![FakeMember {
                    user_id: self.user_id.clone(),
                    admin: true,
                    key: Some(wrapped_key.to_vec()),
                }],
            }),
            Some(w)
                if w.member(&self.user_id).and_then(|m| m.key.as_deref()) == Some(wrapped_key) => {}
            Some(_) => {
                return Err(CoordinatorError::WorkspaceExists("another key".into()).into());
            }
        }
        Ok(())
    }

    fn create(&self, drive: &NewDrive) -> Result<()> {
        {
            let mut failing = lock(&self.failing_creates);
            if *failing > 0 {
                *failing -= 1;
                return Err(anyhow!("the Coordinator is unreachable"));
            }
        }
        let workspace = lock(&self.coordinator.workspaces)
            .iter()
            .find(|w| {
                w.workspace_id == drive.workspace_id
                    && w.set_up
                    && w.member(&self.user_id).is_some()
            })
            .map(|w| (w.generation, w.needs_generation));
        let needs_generation = match workspace {
            None => return Err(no_workspace(&drive.workspace_id)),
            Some((g, _)) if g != drive.generation => {
                bail!("the Drive Key was wrapped for another Workspace Key")
            }
            // A removed Member still has the Workspace Key, so the Drive needs a new key too.
            Some((_, needed)) => needed,
        };
        let mut drives = lock(&self.coordinator.drives);
        if drives.iter().any(|d| d.drive_id == drive.drive_id) {
            return Err(CoordinatorError::DriveExists("taken".into()).into());
        }
        drives.push(DriveRecord {
            workspace_id: drive.workspace_id.clone(),
            drive_id: drive.drive_id,
            generation: 1,
            workspace_generation: drive.generation,
            wrapped_key: drive.wrapped_key.clone(),
            previous_keys: Vec::new(),
            needs_generation,
            agents: Vec::new(),
            head: None,
        });
        Ok(())
    }

    fn agents(&self, workspace_id: &str) -> Result<Vec<AgentRecord>> {
        if !self.admin_of(workspace_id)? {
            return Err(CoordinatorError::NotAdmin("only Admins can".into()).into());
        }
        Ok(lock(&self.coordinator.agents)
            .iter()
            .filter(|a| a.record.workspace_id == workspace_id)
            .map(|a| a.record.clone())
            .collect())
    }

    fn create_agent(&self, workspace_id: &str, agent: &NewAgent) -> Result<CreatedAgent> {
        if !self.admin_of(workspace_id)? {
            return Err(CoordinatorError::NotAdmin("only Admins can".into()).into());
        }
        let drives = self.drives();
        for grant in &agent.drives {
            match drives.iter().find(|d| d.drive_id == grant.drive_id) {
                Some(d) if d.workspace_id == workspace_id && d.generation == grant.generation => {}
                Some(d) if d.workspace_id == workspace_id => {
                    bail!("a Drive Key was sealed for another Drive Key Generation")
                }
                _ => return Err(CoordinatorError::DriveNotFound("no such Drive".into()).into()),
            }
        }
        let mut agents = lock(&self.coordinator.agents);
        let n = agents.len() + 1;
        let mut agent_id = [0u8; 16];
        agent_id[8..].copy_from_slice(&(n as u64).to_be_bytes());
        let record = AgentRecord {
            agent_id,
            workspace_id: workspace_id.to_string(),
            name: agent.name.clone(),
            public_key: agent.public_key,
            drives: agent
                .drives
                .iter()
                .map(|g| (g.drive_id, g.access))
                .collect(),
            created_at: SystemTime::now(),
            last_connected_at: None,
        };
        let api_key = format!("ak_fake_{n}");
        agents.push(FakeAgent {
            record: record.clone(),
            api_key: api_key.clone(),
            grants: agent.drives.clone(),
        });
        Ok(CreatedAgent {
            agent: record,
            api_key,
        })
    }

    fn remove_agent(&self, workspace_id: &str, agent_id: &[u8; 16]) -> Result<()> {
        if !self.admin_of(workspace_id)? {
            return Err(CoordinatorError::NotAdmin("only Admins can".into()).into());
        }
        let mut agents = lock(&self.coordinator.agents);
        let Some(i) = agents
            .iter()
            .position(|a| a.record.workspace_id == workspace_id && a.record.agent_id == *agent_id)
        else {
            return Err(CoordinatorError::AgentNotFound("no such Agent".into()).into());
        };
        let removed = agents.remove(i);
        drop(agents);
        // Each of its Drives needs a new generation, and every mount of it hears so.
        let mut drives = lock(&self.coordinator.drives);
        for grant in &removed.grants {
            if let Some(drive) = drives.iter_mut().find(|d| d.drive_id == grant.drive_id)
                && !drive.needs_generation
            {
                drive.needs_generation = true;
                self.coordinator
                    .live
                    .say(&drive.drive_id, generation_heard(drive));
            }
        }
        Ok(())
    }

    fn create_shared_workspace(&self, name: &str) -> Result<String> {
        if self.coordinator.workspaces_off.load(Ordering::SeqCst) {
            return Err(CoordinatorError::WorkspacesOff("not open yet".into()).into());
        }
        let n = self
            .coordinator
            .organizations
            .fetch_add(1, Ordering::SeqCst)
            + 1;
        let workspace_id = format!("org_fake{n}");
        lock(&self.coordinator.workspaces).push(FakeWorkspace {
            workspace_id: workspace_id.clone(),
            personal: false,
            name: Some(name.to_string()),
            generation: 1,
            previous_keys: Vec::new(),
            needs_generation: false,
            set_up: false,
            members: vec![FakeMember {
                user_id: self.user_id.clone(),
                admin: true,
                key: None,
            }],
        });
        Ok(workspace_id)
    }

    fn set_up_shared_workspace(&self, workspace_id: &str, sealed_key: &[u8]) -> Result<()> {
        let mut workspaces = lock(&self.coordinator.workspaces);
        let workspace = workspaces
            .iter_mut()
            .find(|w| !w.personal && w.workspace_id == workspace_id)
            .ok_or_else(|| no_workspace(workspace_id))?;
        let set_up = workspace.set_up;
        let member = workspace
            .members
            .iter_mut()
            .find(|m| m.user_id == self.user_id)
            .ok_or_else(|| no_workspace(workspace_id))?;
        if !member.admin {
            return Err(CoordinatorError::NotAdmin("only Admins can".into()).into());
        }
        if set_up {
            if member.key.as_deref() == Some(sealed_key) {
                return Ok(());
            }
            return Err(CoordinatorError::WorkspaceExists("another key".into()).into());
        }
        member.key = Some(sealed_key.to_vec());
        workspace.set_up = true;
        Ok(())
    }

    fn invite(&self, workspace_id: &str, email: &str) -> Result<()> {
        self.require_shared_admin(workspace_id)?;
        let name = lock(&self.coordinator.workspaces)
            .iter()
            .find(|w| w.workspace_id == workspace_id)
            .and_then(|w| w.name.clone())
            .unwrap_or_else(|| workspace_id.to_string());
        let invited_by_name = lock(&self.coordinator.accounts)
            .get(&self.user_id)
            .and_then(|a| a.email.clone());
        let email = email.trim().to_lowercase();
        // Clerk lets anyone with an invitation sign up, so an address with no account gets
        // none, and the answer is the same.
        let known = lock(&self.coordinator.accounts).values().any(|a| {
            a.email
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case(&email))
        });
        if !known {
            return Ok(());
        }
        let mut invitations = lock(&self.coordinator.invitations);
        invitations.retain(|(to, i)| !(to == &email && i.workspace_id == workspace_id));
        let invited_at_ms = u64::try_from(invitations.len()).unwrap_or(u64::MAX);
        invitations.push((
            email,
            Invitation {
                workspace_id: workspace_id.to_string(),
                name,
                invited_by: Some(self.user_id.clone()),
                invited_by_name,
                invited_at_ms,
            },
        ));
        Ok(())
    }

    fn invitations(&self) -> Result<Vec<Invitation>> {
        if self.failing_invitations.load(Ordering::SeqCst) {
            bail!("the Coordinator is down");
        }
        let email = self.email();
        let reachable = self.reachable();
        Ok(lock(&self.coordinator.invitations)
            .iter()
            .filter(|(to, i)| Some(to) == email.as_ref() && !reachable.contains(&i.workspace_id))
            .map(|(_, i)| i.clone())
            .collect())
    }

    fn accept_invitation(&self, workspace_id: &str) -> Result<()> {
        let email = self.email();
        let mut invitations = lock(&self.coordinator.invitations);
        if !invitations
            .iter()
            .any(|(to, i)| Some(to) == email.as_ref() && i.workspace_id == workspace_id)
        {
            return Err(CoordinatorError::InvitationNotFound("no invitation".into()).into());
        }
        if self.account_key().is_none() {
            return Err(CoordinatorError::AccountNotSetUp("not set up".into()).into());
        }
        let mut workspaces = lock(&self.coordinator.workspaces);
        let workspace = workspaces
            .iter_mut()
            .find(|w| w.workspace_id == workspace_id)
            .ok_or_else(|| no_workspace(workspace_id))?;
        if workspace.member(&self.user_id).is_none() {
            workspace.members.push(FakeMember {
                user_id: self.user_id.clone(),
                admin: false,
                key: None,
            });
        }
        invitations
            .retain(|(to, i)| !(Some(to) == email.as_ref() && i.workspace_id == workspace_id));
        Ok(())
    }

    fn decline_invitation(&self, workspace_id: &str) -> Result<()> {
        let email = self.email();
        lock(&self.coordinator.invitations)
            .retain(|(to, i)| !(Some(to) == email.as_ref() && i.workspace_id == workspace_id));
        Ok(())
    }

    fn seal_for_member(
        &self,
        workspace_id: &str,
        user_id: &str,
        generation: u32,
        sealed_key: &[u8],
    ) -> Result<()> {
        self.require_shared_admin(workspace_id)?;
        let mut workspaces = lock(&self.coordinator.workspaces);
        let workspace = workspaces
            .iter_mut()
            .find(|w| w.workspace_id == workspace_id)
            .ok_or_else(|| no_workspace(workspace_id))?;
        if generation != workspace.generation || workspace.needs_generation {
            return Err(CoordinatorError::OldGeneration("another generation".into()).into());
        }
        let member = workspace
            .members
            .iter_mut()
            .find(|m| m.user_id == user_id)
            .ok_or_else(|| CoordinatorError::MemberNotFound("not a Member".into()))?;
        // The first Admin's seal stays.
        if member.key.is_none() {
            member.key = Some(sealed_key.to_vec());
        }
        Ok(())
    }
}

impl HeadDirectory for FakeDirectory {
    fn head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>> {
        Ok(self.drive(drive_id)?.head)
    }

    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()> {
        // Refused, as by the Coordinator, to an account that isn't a Member.
        self.drive(drive_id)?;
        swap_head(
            &self.coordinator.drives,
            &self.coordinator.live,
            drive_id,
            expected,
            head,
            generation,
        )
    }

    fn sealed_keys(&self, drive_id: &[u8; 32]) -> Result<SealedKeys> {
        Ok(SealedKeys::from(&self.drive(drive_id)?))
    }

    fn add_generation(&self, drive_id: &[u8; 32], next: &NewGeneration) -> Result<()> {
        let workspace_id = self.drive(drive_id)?.workspace_id;
        let newest = lock(&self.coordinator.workspaces)
            .iter()
            .find(|w| w.workspace_id == workspace_id)
            .is_some_and(|w| !w.needs_generation && w.generation == next.workspace_generation);
        if !newest {
            return Err(CoordinatorError::OldGeneration(
                "it must be wrapped under the newest Workspace Key".into(),
            )
            .into());
        }
        // The Drive's lock is held throughout, as the Durable Object runs one call at a time.
        let mut agents = lock(&self.coordinator.agents);
        let mut drives = lock(&self.coordinator.drives);
        let drive = drives
            .iter_mut()
            .find(|d| d.drive_id == *drive_id)
            .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()))?;
        if !drive.needs_generation || next.generation != drive.generation + 1 {
            return Err(CoordinatorError::OldGeneration("another app made it".into()).into());
        }
        let mut granted: Vec<[u8; 16]> = agents
            .iter()
            .filter(|a| a.grants.iter().any(|g| g.drive_id == *drive_id))
            .map(|a| a.record.agent_id)
            .collect();
        let mut sealed_to: Vec<[u8; 16]> = next.agents.iter().map(|a| a.agent_id).collect();
        granted.sort_unstable();
        sealed_to.sort_unstable();
        if granted != sealed_to {
            return Err(CoordinatorError::AgentsChanged("the Agents changed".into()).into());
        }
        for agent in agents.iter_mut() {
            let sealed = next
                .agents
                .iter()
                .find(|a| a.agent_id == agent.record.agent_id);
            for grant in agent.grants.iter_mut().filter(|g| g.drive_id == *drive_id) {
                if let Some(sealed) = sealed {
                    grant.generation = next.generation;
                    grant.sealed_key.clone_from(&sealed.sealed_key);
                }
            }
        }
        drive.generation = next.generation;
        drive.workspace_generation = next.workspace_generation;
        drive.wrapped_key.clone_from(&next.wrapped_key);
        drive.previous_keys.push(next.previous_key.clone());
        drive.needs_generation = false;
        self.coordinator.live.say(drive_id, generation_heard(drive));
        Ok(())
    }

    fn live_sync(&self, drive_id: &[u8; 32]) -> Result<Box<dyn LiveConnection>> {
        self.drive(drive_id)?;
        connect_live_sync(
            &self.coordinator.drives,
            &self.coordinator.live,
            drive_id,
            &self.user_id,
        )
    }

    fn drives_needing_generation(&self, workspace_id: &str) -> Result<Vec<[u8; 32]>> {
        Ok(crate::drives::needing_generation(
            &self.drives(),
            workspace_id,
        ))
    }

    fn workspace(&self, workspace_id: &str) -> Result<WorkspaceRecord> {
        self.workspaces()
            .into_iter()
            .find(|w| w.workspace_id == workspace_id)
            .ok_or_else(|| no_workspace(workspace_id))
    }

    fn add_workspace_generation(
        &self,
        workspace_id: &str,
        next: &NewWorkspaceGeneration,
    ) -> Result<()> {
        // The Workspace's lock is held throughout, as its Durable Object runs one call at a
        // time.
        let mut workspaces = lock(&self.coordinator.workspaces);
        let workspace = workspaces
            .iter_mut()
            .find(|w| {
                w.workspace_id == workspace_id && !w.personal && w.member(&self.user_id).is_some()
            })
            .ok_or_else(|| no_workspace(workspace_id))?;
        if !workspace.needs_generation || next.generation != workspace.generation + 1 {
            return Err(CoordinatorError::OldGeneration("another app made it".into()).into());
        }
        let mut sealed: Vec<&str> = workspace
            .members
            .iter()
            .filter(|m| m.key.is_some())
            .map(|m| m.user_id.as_str())
            .collect();
        let mut sealed_to: Vec<&str> = next.members.iter().map(|m| m.user_id.as_str()).collect();
        sealed.sort_unstable();
        sealed_to.sort_unstable();
        if sealed != sealed_to {
            return Err(CoordinatorError::MembersChanged("the Members changed".into()).into());
        }
        for member in &mut workspace.members {
            if let Some(key) = next.members.iter().find(|m| m.user_id == member.user_id) {
                member.key = Some(key.sealed_key.clone());
            }
        }
        workspace.generation = next.generation;
        workspace.previous_keys.push(next.previous_key.clone());
        workspace.needs_generation = false;
        Ok(())
    }
}

/// The Coordinator as one Agent of a [`FakeDirectory`]'s account reaches it: only the Drives
/// it was made for, with their keys sealed to it, and their Heads, which it moves only if it
/// is read-write. Every call is refused once the Agent is removed.
#[derive(Debug)]
pub struct FakeAgentDirectory {
    api_key: String,
    drives: Arc<Mutex<Vec<DriveRecord>>>,
    live: Arc<FakeLiveSync>,
    agents: Arc<Mutex<Vec<FakeAgent>>>,
}

impl FakeAgentDirectory {
    /// The Agent's grant on `drive_id`, recording that it connected.
    fn grant(&self, drive_id: &[u8; 32]) -> Result<AgentGrant> {
        self.signed_in()?
            .1
            .into_iter()
            .find(|g| g.drive_id == *drive_id)
            .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()).into())
    }

    /// The Agent's ID and grants, if its API key still signs it in, recording that it
    /// connected.
    fn signed_in(&self) -> Result<([u8; 16], Vec<AgentGrant>)> {
        let mut agents = lock(&self.agents);
        let agent = agents
            .iter_mut()
            .find(|a| a.api_key == self.api_key)
            .ok_or_else(|| CoordinatorError::NotSignedIn("the Agent token is not valid".into()))?;
        agent.record.last_connected_at = Some(SystemTime::now());
        Ok((agent.record.agent_id, agent.grants.clone()))
    }
}

impl AgentDirectory for FakeAgentDirectory {
    fn drives(&self) -> Result<AgentDriveListing> {
        let (agent_id, grants) = self.signed_in()?;
        let drives = lock(&self.drives);
        let drives = grants
            .into_iter()
            .filter_map(|grant| {
                let drive = drives.iter().find(|d| d.drive_id == grant.drive_id)?;
                Some(AgentDriveRecord {
                    workspace_id: drive.workspace_id.clone(),
                    drive_id: grant.drive_id,
                    access: grant.access,
                    generation: grant.generation,
                    sealed_key: grant.sealed_key,
                    previous_keys: drive.previous_keys.clone(),
                    head: drive.head,
                })
            })
            .collect();
        Ok(AgentDriveListing { agent_id, drives })
    }
}

impl HeadDirectory for FakeAgentDirectory {
    fn head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>> {
        self.grant(drive_id)?;
        current_head(&lock(&self.drives), drive_id)
    }

    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()> {
        if self.grant(drive_id)?.access != DriveAccess::ReadWrite {
            return Err(CoordinatorError::ReadOnly("this Agent may only read".into()).into());
        }
        swap_head(
            &self.drives,
            &self.live,
            drive_id,
            expected,
            head,
            generation,
        )
    }

    fn sealed_keys(&self, drive_id: &[u8; 32]) -> Result<SealedKeys> {
        self.grant(drive_id)?;
        self.drives()?
            .drives
            .iter()
            .find(|d| d.drive_id == *drive_id)
            .map(SealedKeys::from)
            .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()).into())
    }

    fn add_generation(&self, _drive_id: &[u8; 32], _generation: &NewGeneration) -> Result<()> {
        bail!("an Agent can't make a Drive Key Generation")
    }

    fn live_sync(&self, drive_id: &[u8; 32]) -> Result<Box<dyn LiveConnection>> {
        self.grant(drive_id)?;
        connect_live_sync(&self.drives, &self.live, drive_id, "agent")
    }
}

/// Moves Drive `drive_id`'s Head from `expected` to `head` among `drives`, and pushes the
/// move over Live Sync, as the Drive's Durable Object does.
fn swap_head(
    drives: &Mutex<Vec<DriveRecord>>,
    live: &FakeLiveSync,
    drive_id: &[u8; 32],
    expected: Option<Head>,
    head: Head,
    generation: u32,
) -> Result<()> {
    let mut drives = lock(drives);
    let drive = drives
        .iter_mut()
        .find(|d| d.drive_id == *drive_id)
        .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()))?;
    if generation != drive.generation {
        return Err(
            CoordinatorError::OldGeneration("the Drive has a newer generation".into()).into(),
        );
    }
    if drive.head != expected {
        return Err(CoordinatorError::HeadMoved {
            current: drive.head,
        }
        .into());
    }
    drive.head = Some(head);
    live.push(drive_id, head);
    Ok(())
}

/// Opens a Live Sync connection on Drive `drive_id` for `caller`, which first hears the Head
/// now.
fn connect_live_sync(
    drives: &Arc<Mutex<Vec<DriveRecord>>>,
    live: &Arc<FakeLiveSync>,
    drive_id: &[u8; 32],
    caller: &str,
) -> Result<Box<dyn LiveConnection>> {
    if live.cut.load(Ordering::SeqCst) {
        bail!("the Coordinator is unreachable");
    }
    let records = lock(drives);
    let head = current_head(&records, drive_id)?;
    let (tx, rx) = mpsc::channel();
    let id = live.next_id.fetch_add(1, Ordering::SeqCst);
    // Said first, under the same lock as every move, as the Durable Object does.
    let _ = tx.send(Heard::Current(head));
    if let Some(drive) = records.iter().find(|d| d.drive_id == *drive_id) {
        let _ = tx.send(generation_heard(drive));
    }
    lock(&live.connections).push(Listener {
        id,
        drive_id: *drive_id,
        caller: caller.to_string(),
        tx,
    });
    Ok(Box::new(FakeLive {
        id,
        drive_id: *drive_id,
        rx,
        drives: Arc::clone(drives),
        live: Arc::clone(live),
    }))
}

/// The Head of Drive `drive_id` among `drives`.
fn current_head(drives: &[DriveRecord], drive_id: &[u8; 32]) -> Result<Option<Head>> {
    Ok(drives
        .iter()
        .find(|d| d.drive_id == *drive_id)
        .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()))?
        .head)
}

/// A mount's end of one of [`FakeDirectory`]'s Live Sync connections.
struct FakeLive {
    id: u64,
    drive_id: [u8; 32],
    rx: mpsc::Receiver<Heard>,
    drives: Arc<Mutex<Vec<DriveRecord>>>,
    live: Arc<FakeLiveSync>,
}

impl LiveConnection for FakeLive {
    fn next(&mut self, wait: Duration) -> Result<Option<Heard>> {
        match self.rx.recv_timeout(wait) {
            Ok(heard) => Ok(Some(heard)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("the Live Sync connection was lost"),
        }
    }

    fn ask_current(&mut self) -> Result<()> {
        let drives = lock(&self.drives);
        let connections = lock(&self.live.connections);
        let listener = connections
            .iter()
            .find(|l| l.id == self.id)
            .ok_or_else(|| anyhow!("the Live Sync connection was lost"))?;
        let _ = listener
            .tx
            .send(Heard::Current(current_head(&drives, &self.drive_id)?));
        Ok(())
    }
}

impl Drop for FakeLive {
    fn drop(&mut self) {
        lock(&self.live.connections).retain(|l| l.id != self.id);
    }
}

/// Records in memory, as a folder of files would keep them.
#[derive(Debug, Default)]
pub struct MemoryRecords(Mutex<HashMap<String, Vec<u8>>>);

impl MemoryRecords {
    /// The names of the records kept.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = lock(&self.0).keys().cloned().collect();
        names.sort();
        names
    }
}

impl RecordStore for MemoryRecords {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(lock(&self.0).get(name).cloned())
    }

    fn save(&self, name: &str, record: &[u8]) -> Result<()> {
        lock(&self.0).insert(name.to_string(), record.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<()> {
        lock(&self.0).remove(name);
        Ok(())
    }
}

/// A memory-pressure level a test sets.
#[derive(Debug, Default)]
pub struct FakeMemoryPressure(Mutex<MemoryPressure>);

impl FakeMemoryPressure {
    /// Sets the level the device reports from now on.
    pub fn set(&self, level: MemoryPressure) {
        *lock(&self.0) = level;
    }
}

impl MemoryPressureSignal for FakeMemoryPressure {
    fn level(&self) -> Option<MemoryPressure> {
        Some(*lock(&self.0))
    }
}

/// Saves a file into a served Drive, as an app would through the mount.
type Saver = Arc<dyn Fn(&str, &[u8]) -> Result<()> + Send + Sync>;

/// Reads a whole file of a served Drive, as an app would through the mount.
type Reader = Arc<dyn Fn(&str) -> Result<Vec<u8>> + Send + Sync>;

/// One mount the fake mount table lists.
struct FakeMount {
    tag: String,
    /// How apps save into it, while a server serves it. `None` for a mount left by a
    /// server that stopped.
    saver: Option<Saver>,
    /// How apps read from it, while a server serves it.
    reader: Option<Reader>,
}

/// The mount table and the mount adapter, in memory. A served Drive takes saves through
/// [`save`](Self::save), and leaves the table when unmounted, as by Eject in Finder.
#[derive(Default)]
pub struct FakeMounts {
    mounts: Mutex<HashMap<PathBuf, FakeMount>>,
    /// Whether files are open on every mount, so only a forced unmount succeeds.
    busy: AtomicBool,
}

impl std::fmt::Debug for FakeMounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mounted: Vec<PathBuf> = lock(&self.mounts).keys().cloned().collect();
        f.debug_struct("FakeMounts")
            .field("mounted", &mounted)
            .finish_non_exhaustive()
    }
}

impl FakeMounts {
    /// Saves `content` as the file `name` at the top of the Drive mounted at
    /// `mountpoint`, as an app would.
    ///
    /// # Errors
    ///
    /// Returns an error if nothing serves a Drive there, or the Drive refuses the save.
    pub fn save(&self, mountpoint: &Path, name: &str, content: &[u8]) -> Result<()> {
        let saver = lock(&self.mounts)
            .get(&canonical(mountpoint))
            .and_then(|m| m.saver.clone())
            .ok_or_else(|| anyhow!("no Drive is served at {}", mountpoint.display()))?;
        saver(name, content)
    }

    /// The whole content of the file `name` at the top of the Drive mounted at
    /// `mountpoint`, as an app would read it.
    ///
    /// # Errors
    ///
    /// Returns an error if nothing serves a Drive there, or it has no such file.
    pub fn read(&self, mountpoint: &Path, name: &str) -> Result<Vec<u8>> {
        let reader = lock(&self.mounts)
            .get(&canonical(mountpoint))
            .and_then(|m| m.reader.clone())
            .ok_or_else(|| anyhow!("no Drive is served at {}", mountpoint.display()))?;
        reader(name)
    }

    /// Whether a Drive is mounted at `mountpoint`.
    #[must_use]
    pub fn is_mounted(&self, mountpoint: &Path) -> bool {
        lock(&self.mounts).contains_key(&canonical(mountpoint))
    }

    /// Unmounts the Drive at `mountpoint` from outside slashfs, as Eject in Finder does.
    pub fn eject(&self, mountpoint: &Path) {
        lock(&self.mounts).remove(&canonical(mountpoint));
    }

    /// Leaves a mount of the Drive with tag `tag` at `mountpoint` with no server behind it,
    /// as a Client killed while serving leaves it.
    pub fn leave_dead_mount(&self, mountpoint: &Path, tag: &str) {
        let mount = FakeMount {
            tag: tag.to_string(),
            saver: None,
            reader: None,
        };
        lock(&self.mounts).insert(canonical(mountpoint), mount);
    }

    /// Opens files on every mount, or closes them: while they are open, only a forced
    /// unmount succeeds.
    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }
}

/// `path` as the mount table lists it: with its parent resolved.
fn canonical(path: &Path) -> PathBuf {
    match (path.parent().map(Path::canonicalize), path.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

/// A Drive [`FakeMounts`] serves.
pub struct FakeServed {
    mounts: Arc<FakeMounts>,
    mountpoint: PathBuf,
}

impl std::fmt::Debug for FakeServed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeServed")
            .field("mountpoint", &self.mountpoint)
            .finish_non_exhaustive()
    }
}

impl ServedMount for FakeServed {
    fn check(&mut self) -> Result<Serving> {
        let mounts = lock(&self.mounts.mounts);
        Ok(match mounts.get(&self.mountpoint) {
            Some(m) if m.saver.is_some() => Serving::Mounted,
            _ => Serving::Unmounted,
        })
    }
}

impl Drop for FakeServed {
    fn drop(&mut self) {
        // The server is gone, so nothing takes saves any more.
        if let Some(mount) = lock(&self.mounts.mounts).get_mut(&self.mountpoint) {
            mount.saver = None;
            mount.reader = None;
        }
    }
}

impl MountAdapter for Arc<FakeMounts> {
    type Served = FakeServed;

    fn serve<S: Storage + Send + Sync + 'static>(
        &self,
        view: Arc<DriveView<S>>,
        tag: &str,
        mountpoint: &Path,
    ) -> Result<FakeServed> {
        let reader: Reader = {
            let view = Arc::clone(&view);
            Arc::new(move |name| {
                let file = view.lookup(ROOT, name)?;
                let size = view.getattr(file)?.size;
                let count = u32::try_from(size).map_err(|_| anyhow!("{name} is too big"))?;
                Ok(view.read(file, 0, count)?.0)
            })
        };
        let saver: Saver = Arc::new(move |name, content| {
            let file = view.create_file(ROOT, name, false)?;
            view.write(file.id, 0, content)?;
            Ok(())
        });
        let mountpoint = canonical(mountpoint);
        let mount = FakeMount {
            tag: tag.to_string(),
            saver: Some(saver),
            reader: Some(reader),
        };
        let mut mounts = lock(&self.mounts);
        if mounts.contains_key(&mountpoint) {
            bail!(
                "mount_nfs failed: something is mounted at {} already",
                mountpoint.display()
            );
        }
        mounts.insert(mountpoint.clone(), mount);
        Ok(FakeServed {
            mounts: Arc::clone(self),
            mountpoint,
        })
    }

    fn unmount(&self, mountpoint: &Path, force: bool) -> std::io::Result<()> {
        if self.busy.load(Ordering::SeqCst) && !force {
            return Err(std::io::Error::other("umount failed: Resource busy"));
        }
        match lock(&self.mounts).remove(&canonical(mountpoint)) {
            Some(_) => Ok(()),
            None => Err(std::io::Error::other(
                "umount failed: not currently mounted",
            )),
        }
    }

    fn drives(&self) -> std::io::Result<Vec<MountedDrive>> {
        let mut drives: Vec<MountedDrive> = lock(&self.mounts)
            .iter()
            .map(|(mountpoint, m)| MountedDrive {
                tag: m.tag.clone(),
                mountpoint: mountpoint.clone(),
            })
            .collect();
        drives.sort_by(|a, b| a.mountpoint.cmp(&b.mountpoint));
        Ok(drives)
    }

    fn mounted_at(&self, mountpoint: &Path) -> std::io::Result<Option<MountedAt>> {
        Ok(lock(&self.mounts).get(mountpoint).map(|m| MountedAt {
            source: format!("localhost:/slashfs-{}", m.tag),
            drive_tag: Some(m.tag.clone()),
        }))
    }
}
