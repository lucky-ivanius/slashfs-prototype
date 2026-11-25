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
    AccountRecord, AgentDriveRecord, AgentGrant, AgentRecord, CoordinatorError, CreatedAgent,
    DriveAccess, DriveAgent, DriveRecord, NewAgent, NewDrive, NewGeneration, WorkspaceRecord,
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

/// One account's public key, personal Workspace, Drives and Agents, kept the way the
/// Coordinator keeps them. Its Live Sync pushes every Head move to each connection on the
/// Drive, as the Drive's Durable Object does, and can be cut off. [`as_agent`](Self::as_agent)
/// reaches it as one of its Agents. Removing an Agent marks its Drives as needing a new
/// Drive Key Generation, and Live Sync says so (ADR-0017).
#[derive(Debug)]
pub struct FakeDirectory {
    user_id: String,
    account_key: Mutex<Option<[u8; 32]>>,
    /// The devices that have opened the account's Drives, by device ID.
    devices: Mutex<HashSet<DeviceId>>,
    recovery_key_copied: AtomicBool,
    workspaces: Mutex<Vec<WorkspaceRecord>>,
    /// Shared with the Live Sync connections, which read the Head under the same lock as
    /// moves push it, so they hear everything in the order it happened.
    drives: Arc<Mutex<Vec<DriveRecord>>>,
    live: Arc<FakeLiveSync>,
    /// The account's Agents, shared with their [`FakeAgentDirectory`]s.
    agents: Arc<Mutex<Vec<FakeAgent>>>,
    /// How many of the next `create` calls fail as if the Coordinator were down.
    pub failing_creates: Mutex<usize>,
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
    tx: mpsc::Sender<Heard>,
}

impl FakeLiveSync {
    /// Tells every connection on Drive `drive_id` that its Head moved.
    fn push(&self, drive_id: &[u8; 32], head: Head) {
        self.say(drive_id, Heard::Moved(head));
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

impl Default for FakeDirectory {
    fn default() -> Self {
        Self::for_user(TEST_USER)
    }
}

impl FakeDirectory {
    /// The account `user_id`, which is not set up yet: it has no public key, no personal
    /// Workspace and no Drives.
    #[must_use]
    pub fn for_user(user_id: &str) -> Self {
        Self {
            user_id: user_id.to_string(),
            account_key: Mutex::default(),
            devices: Mutex::default(),
            recovery_key_copied: AtomicBool::new(false),
            workspaces: Mutex::default(),
            drives: Arc::default(),
            live: Arc::default(),
            agents: Arc::default(),
            failing_creates: Mutex::new(0),
        }
    }

    /// The Coordinator as the Agent whose API key is `api_key` reaches it. It refuses every
    /// call once the Agent is removed, as the Coordinator does.
    #[must_use]
    pub fn as_agent(&self, api_key: &str) -> FakeAgentDirectory {
        FakeAgentDirectory {
            api_key: api_key.to_string(),
            drives: Arc::clone(&self.drives),
            live: Arc::clone(&self.live),
            agents: Arc::clone(&self.agents),
        }
    }

    /// The grants of the account's Agents, by Agent ID, as the Drives' Durable Objects keep
    /// them.
    #[must_use]
    pub fn agent_grants(&self) -> Vec<([u8; 16], Vec<AgentGrant>)> {
        lock(&self.agents)
            .iter()
            .map(|a| (a.record.agent_id, a.grants.clone()))
            .collect()
    }

    /// Every Drive the account has, as the Coordinator keeps it, each with the Agents a new
    /// generation is to be sealed to while it needs one.
    #[must_use]
    pub fn drives(&self) -> Vec<DriveRecord> {
        let agents = lock(&self.agents);
        lock(&self.drives)
            .iter()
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
            .collect()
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
        *lock(&self.account_key)
    }

    /// How many devices have opened the account's Drives.
    #[must_use]
    pub fn device_count(&self) -> usize {
        lock(&self.devices).len()
    }

    /// The account's Workspaces that are set up, as the Coordinator keeps them.
    #[must_use]
    pub fn workspaces(&self) -> Vec<WorkspaceRecord> {
        lock(&self.workspaces).clone()
    }

    /// Lists `record` among the account's Drives as it is, as a Coordinator that made it up
    /// or moved it would.
    pub fn plant(&self, record: DriveRecord) {
        lock(&self.drives).push(record);
    }

    /// Moves a Drive's Head as another writer's Commit would, and pushes the move over Live
    /// Sync.
    ///
    /// # Panics
    ///
    /// Panics if the account has no Drive `drive_id`.
    pub fn move_behind_the_clients_back(&self, drive_id: &[u8; 32], head: Head) {
        let mut drives = lock(&self.drives);
        let drive = drives
            .iter_mut()
            .find(|d| d.drive_id == *drive_id)
            .expect("the account has this Drive");
        drive.head = Some(head);
        self.live.push(drive_id, head);
    }

    /// Drops every Live Sync connection, and refuses new ones until
    /// [`restore_live_sync`](Self::restore_live_sync), as when the network goes.
    pub fn cut_live_sync(&self) {
        self.live.cut.store(true, Ordering::SeqCst);
        lock(&self.live.connections).clear();
    }

    /// Lets Live Sync connect again.
    pub fn restore_live_sync(&self) {
        self.live.cut.store(false, Ordering::SeqCst);
    }
}

impl DriveDirectory for FakeDirectory {
    fn list(&self) -> Result<Listing> {
        Ok(Listing {
            user_id: self.user_id.clone(),
            workspaces: self.workspaces(),
            drives: self.drives(),
        })
    }

    fn set_account_key(&self, public_key: &[u8; 32]) -> Result<()> {
        let mut stored = lock(&self.account_key);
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
        let mut workspaces = lock(&self.workspaces);
        match workspaces.iter().find(|w| w.personal) {
            None => workspaces.push(WorkspaceRecord {
                workspace_id: self.user_id.clone(),
                personal: true,
                generation: 1,
                wrapped_key: wrapped_key.to_vec(),
            }),
            Some(w) if w.wrapped_key == wrapped_key => {}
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
        let generation = self
            .workspaces()
            .into_iter()
            .find(|w| w.workspace_id == drive.workspace_id)
            .map(|w| w.generation);
        match generation {
            None => bail!("you have no Workspace with ID {}", drive.workspace_id),
            Some(g) if g != drive.generation => {
                bail!("the Drive Key was wrapped for another Drive Key Generation")
            }
            Some(_) => {}
        }
        let mut drives = lock(&self.drives);
        if drives.iter().any(|d| d.drive_id == drive.drive_id) {
            return Err(CoordinatorError::DriveExists("taken".into()).into());
        }
        drives.push(DriveRecord {
            workspace_id: drive.workspace_id.clone(),
            drive_id: drive.drive_id,
            generation: drive.generation,
            wrapped_key: drive.wrapped_key.clone(),
            previous_keys: Vec::new(),
            needs_generation: false,
            agents: Vec::new(),
            head: None,
        });
        Ok(())
    }

    fn agents(&self, workspace_id: &str) -> Result<Vec<AgentRecord>> {
        if workspace_id != self.user_id {
            bail!("you have no Workspace with ID {workspace_id}");
        }
        Ok(lock(&self.agents)
            .iter()
            .map(|a| a.record.clone())
            .collect())
    }

    fn create_agent(&self, workspace_id: &str, agent: &NewAgent) -> Result<CreatedAgent> {
        if workspace_id != self.user_id || !self.workspaces().iter().any(|w| w.personal) {
            bail!("you have no Workspace with ID {workspace_id}");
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
        let mut agents = lock(&self.agents);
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
        let mut agents = lock(&self.agents);
        let Some(i) = agents
            .iter()
            .position(|a| a.record.workspace_id == workspace_id && a.record.agent_id == *agent_id)
        else {
            return Err(CoordinatorError::AgentNotFound("no such Agent".into()).into());
        };
        let removed = agents.remove(i);
        drop(agents);
        // Each of its Drives needs a new generation, and every mount of it hears so.
        let mut drives = lock(&self.drives);
        for grant in &removed.grants {
            if let Some(drive) = drives.iter_mut().find(|d| d.drive_id == grant.drive_id)
                && !drive.needs_generation
            {
                drive.needs_generation = true;
                self.live.say(&drive.drive_id, generation_heard(drive));
            }
        }
        Ok(())
    }
}

impl HeadDirectory for FakeDirectory {
    fn head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>> {
        Ok(self
            .drives()
            .into_iter()
            .find(|d| d.drive_id == *drive_id)
            .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()))?
            .head)
    }

    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()> {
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
        Ok(SealedKeys::from(&self.drive(drive_id)?))
    }

    fn add_generation(&self, drive_id: &[u8; 32], next: &NewGeneration) -> Result<()> {
        // The Drive's lock is held throughout, as the Durable Object runs one call at a time.
        let mut agents = lock(&self.agents);
        let mut drives = lock(&self.drives);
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
        drive.wrapped_key.clone_from(&next.wrapped_key);
        drive.previous_keys.push(next.previous_key.clone());
        drive.needs_generation = false;
        self.live.say(drive_id, generation_heard(drive));
        Ok(())
    }

    fn live_sync(&self, drive_id: &[u8; 32]) -> Result<Box<dyn LiveConnection>> {
        connect_live_sync(&self.drives, &self.live, drive_id)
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
            .into_iter()
            .find(|g| g.drive_id == *drive_id)
            .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()).into())
    }

    /// The Agent's grants, if its API key still signs it in, recording that it connected.
    fn signed_in(&self) -> Result<Vec<AgentGrant>> {
        let mut agents = lock(&self.agents);
        let agent = agents
            .iter_mut()
            .find(|a| a.api_key == self.api_key)
            .ok_or_else(|| CoordinatorError::NotSignedIn("the Agent token is not valid".into()))?;
        agent.record.last_connected_at = Some(SystemTime::now());
        Ok(agent.grants.clone())
    }
}

impl AgentDirectory for FakeAgentDirectory {
    fn drives(&self) -> Result<Vec<AgentDriveRecord>> {
        let grants = self.signed_in()?;
        let drives = lock(&self.drives);
        Ok(grants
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
            .collect())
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
        connect_live_sync(&self.drives, &self.live, drive_id)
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

/// Opens a Live Sync connection on Drive `drive_id`, which first hears the Head now.
fn connect_live_sync(
    drives: &Arc<Mutex<Vec<DriveRecord>>>,
    live: &Arc<FakeLiveSync>,
    drive_id: &[u8; 32],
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
