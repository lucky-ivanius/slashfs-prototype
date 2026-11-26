//! Drive Key Generations on a Client (SPEC §5.1, §5.6, ADR-0017).
//!
//! Removing an Agent marks each of its Drives as needing a new Drive Key Generation, and the
//! Coordinator says so over Live Sync. The first Member's app to hear it makes the next
//! generation with [`catch_up`]: a fresh Drive Key that holds the current one encrypted under
//! it, wrapped under the Workspace Key and sealed to every Agent left. The Coordinator keeps
//! it only if the Drive is still at the generation before it, so when two apps make it at
//! once, the one that loses reads the winner's instead. Every other mount, an Agent's
//! included, hears of the new generation and fetches it with [`newest`]. Nothing is
//! encrypted again: the newest Drive Key opens every older one.
//!
//! Removing a Member of a shared Workspace marks the Workspace and every one of its Drives
//! (ADR-0017). Before a Member's app makes a Drive's next generation, it makes the
//! Workspace's: a fresh Workspace Key, sealed to every Member left, that holds the current
//! one encrypted under it. The Coordinator keeps that only if the Workspace is still at the
//! generation before, so the app that loses reads the winner's. The new Drive Key is then
//! wrapped under the new Workspace Key, which the removed Member never gets, and every other
//! Member's app fetches the newer Workspace Key when it meets a Drive Key wrapped under it.
//! The app that makes a Drive's generation then makes it for every other Drive of the
//! Workspace that needs one, so a Drive nobody mounts, as one only Agents write to, gets it
//! too.
//!
//! A [`KeyOpener`] is what opens a Drive's keys on this device: the Workspace Keys for a
//! Member, the Agent's secret key for an Agent. It exists only in RAM, like the keys it
//! opens.

use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use slashfs_core::coordinator::{
    AgentDriveRecord, CoordinatorError, DriveAgent, DriveRecord, NewGeneration,
    NewWorkspaceGeneration, SealedForAgent, SealedForMember, WorkspaceRecord,
};
use slashfs_core::crypto::agent::{AgentSecretKey, seal_drive_key};
use slashfs_core::crypto::member::{WorkspaceKeys, seal_workspace_key};
use slashfs_core::crypto::{DriveKeys, KeyBinding, MasterKey, UnwrappedDriveKey};

use crate::drives::HeadDirectory;

/// How many times [`catch_up`] tries to make a generation before it reads whatever the Drive
/// has. Another app making it first, or the Drive's Agents changing meanwhile, each cost one.
const MAKE_ATTEMPTS: u32 = 3;

/// A Drive's keys as the Coordinator keeps them for one caller: the newest Drive Key wrapped
/// under the Workspace Key for a Member or sealed to an Agent, and the older ones, each
/// encrypted under the one after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedKeys {
    /// The newest generation, from 1.
    pub generation: u32,
    /// The generation of the Workspace Key the newest Drive Key is wrapped under, for a
    /// Member. Always 1 for an Agent, which has no Workspace Key.
    pub workspace_generation: u32,
    /// The newest Drive Key, with the Drive's name, wrapped or sealed.
    pub key: Vec<u8>,
    /// Each earlier Drive Key, encrypted under the Drive Key of the generation after it,
    /// oldest first.
    pub previous_keys: Vec<Vec<u8>>,
    /// Whether the Drive needs a new generation. Always false for an Agent, which can't make
    /// one.
    pub needs_generation: bool,
    /// The Agents a new generation is to be sealed to, while one is needed.
    pub agents: Vec<DriveAgent>,
}

impl From<&DriveRecord> for SealedKeys {
    fn from(record: &DriveRecord) -> Self {
        Self {
            generation: record.generation,
            workspace_generation: record.workspace_generation,
            key: record.wrapped_key.clone(),
            previous_keys: record.previous_keys.clone(),
            needs_generation: record.needs_generation,
            agents: record.agents.clone(),
        }
    }
}

impl From<&AgentDriveRecord> for SealedKeys {
    fn from(record: &AgentDriveRecord) -> Self {
        Self {
            generation: record.generation,
            workspace_generation: 1,
            key: record.sealed_key.clone(),
            previous_keys: record.previous_keys.clone(),
            needs_generation: false,
            agents: Vec::new(),
        }
    }
}

/// A Drive's keys, opened, and its name, which is sealed with the newest one.
#[derive(Debug, Clone)]
pub struct OpenedKeys {
    /// Every generation of the Drive's keys.
    pub keys: DriveKeys,
    /// The Drive's name.
    pub name: String,
}

/// What opens a Drive's keys on this device. See the module docs. `Debug` leaves it out.
#[derive(Clone)]
pub struct KeyOpener(Opener);

#[derive(Clone)]
enum Opener {
    /// A Member's, with the Workspace's Workspace Keys.
    Member(Arc<MemberKeys>),
    /// An Agent's, with its secret key.
    Agent(Arc<AgentSecretKey>),
}

/// The Workspace Keys a Member's device has opened for one Workspace, shared by every Drive
/// of it this device opened, so a newer one fetched for one Drive opens the others.
struct MemberKeys {
    workspace_id: String,
    /// What opens the newer Workspace Keys of a shared Workspace: the account's Master Key,
    /// whose key pair they are sealed to. `None` for a personal Workspace, whose Workspace
    /// Key never changes: it has no Members to remove.
    master: Option<Arc<MasterKey>>,
    keys: Mutex<WorkspaceKeys>,
}

impl MemberKeys {
    fn keys(&self) -> WorkspaceKeys {
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keeps `keys`, unless a newer generation is kept already.
    fn keep(&self, keys: WorkspaceKeys) {
        let mut kept = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if keys.generation() >= kept.generation() {
            *kept = keys;
        }
    }

    /// Reads the Workspace from `directory` and opens its newest Workspace Key, which this
    /// then keeps. Returns the Workspace as the Coordinator keeps it.
    fn refresh<D: HeadDirectory + ?Sized>(&self, directory: &D) -> Result<WorkspaceRecord> {
        let Some(master) = &self.master else {
            bail!("a personal Workspace has one Workspace Key");
        };
        let record = directory.workspace(&self.workspace_id)?;
        let sealed = record
            .key
            .as_deref()
            .ok_or_else(|| anyhow!("no Workspace Key is sealed to this account yet"))?;
        let newest = master
            .open_workspace_key(&self.workspace_id, record.generation, sealed)
            .context("opening the Workspace's newest Workspace Key")?;
        let keys = WorkspaceKeys::open(
            &self.workspace_id,
            record.generation,
            newest,
            &record.previous_keys,
        )
        .context("opening the Workspace's earlier Workspace Keys")?;
        self.keep(keys);
        Ok(record)
    }

    /// Makes the Workspace's next Workspace Key if it needs one, as [`catch_up`] does for a
    /// Drive's keys. Afterwards this keeps the Workspace's newest Workspace Key.
    fn catch_up<D: HeadDirectory + ?Sized>(&self, directory: &D) -> Result<()> {
        if self.master.is_none() {
            return Ok(());
        }
        for _ in 0..MAKE_ATTEMPTS {
            let record = self.refresh(directory)?;
            if !record.needs_generation {
                return Ok(());
            }
            let current = self.keys();
            let (keys, previous_key) = current.next(&self.workspace_id)?;
            let members = record
                .members
                .iter()
                .map(|member| {
                    Ok(SealedForMember {
                        user_id: member.user_id.clone(),
                        sealed_key: seal_workspace_key(
                            &member.public_key,
                            &self.workspace_id,
                            keys.generation(),
                            keys.newest(),
                        )?,
                    })
                })
                .collect::<Result<_, slashfs_core::Error>>()
                .context("sealing a new Workspace Key")?;
            let next = NewWorkspaceGeneration {
                generation: keys.generation(),
                previous_key,
                members,
            };
            match directory.add_workspace_generation(&self.workspace_id, &next) {
                Ok(()) => {
                    tracing::info!(
                        generation = next.generation,
                        "made a new generation of a Workspace Key"
                    );
                    self.keep(keys);
                    return Ok(());
                }
                Err(error) => match error.downcast_ref::<CoordinatorError>() {
                    // Another app made it first, or the Members changed: read it again.
                    Some(
                        CoordinatorError::OldGeneration(_) | CoordinatorError::MembersChanged(_),
                    ) => {}
                    _ => return Err(error.context("storing a new Workspace Key")),
                },
            }
        }
        self.refresh(directory).map(|_| ())
    }

    /// Makes sure this keeps the Workspace Key of `generation`, fetching the Workspace's
    /// newest if it doesn't.
    fn ensure<D: HeadDirectory + ?Sized>(&self, directory: &D, generation: u32) -> Result<()> {
        if self.keys().at(generation).is_none() {
            self.refresh(directory)?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for KeyOpener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Opener::Member(_) => "KeyOpener::Member(..)",
            Opener::Agent(_) => "KeyOpener::Agent(..)",
        })
    }
}

impl KeyOpener {
    /// A Member's, for the Drives of Workspace `workspace_id`, whose Workspace Keys are
    /// `keys`. `master` opens a shared Workspace's newer ones; a personal Workspace has none.
    pub(crate) fn member(
        workspace_id: &str,
        keys: WorkspaceKeys,
        master: Option<Arc<MasterKey>>,
    ) -> Self {
        Self(Opener::Member(Arc::new(MemberKeys {
            workspace_id: workspace_id.to_string(),
            master,
            keys: Mutex::new(keys),
        })))
    }

    /// An Agent's, with its secret key.
    pub(crate) fn agent(key: Arc<AgentSecretKey>) -> Self {
        Self(Opener::Agent(key))
    }

    /// Whether it is a Member's, which can make a new generation.
    #[must_use]
    pub fn is_member(&self) -> bool {
        matches!(self.0, Opener::Member(_))
    }

    /// Makes sure this can open a Drive Key wrapped under generation `generation` of the
    /// Workspace Key, fetching a newer Workspace Key from `directory` if it must.
    fn ensure<D: HeadDirectory + ?Sized>(&self, directory: &D, generation: u32) -> Result<()> {
        match &self.0 {
            Opener::Member(member) => member.ensure(directory, generation),
            Opener::Agent(_) => Ok(()),
        }
    }

    /// Opens Drive `drive_id`'s keys as the Coordinator keeps them for this caller.
    ///
    /// # Errors
    ///
    /// Returns [`slashfs_core::Error::Decrypt`] if the newest key doesn't open for this
    /// Drive at its generation, or the chain of previous keys doesn't open under it.
    pub fn open(&self, drive_id: &[u8; 32], sealed: &SealedKeys) -> Result<OpenedKeys> {
        let UnwrappedDriveKey { key, name } = match &self.0 {
            Opener::Member(member) => {
                let keys = member.keys();
                // A Drive Key wrapped under a Workspace Key this device hasn't opened.
                let key = keys
                    .at(sealed.workspace_generation)
                    .ok_or(slashfs_core::Error::Decrypt)?;
                key.unwrap_drive_key(
                    &KeyBinding {
                        workspace_id: &member.workspace_id,
                        generation: sealed.generation,
                    },
                    drive_id,
                    &sealed.key,
                )?
            }
            Opener::Agent(secret) => {
                secret.open_drive_key(drive_id, sealed.generation, &sealed.key)?
            }
        };
        let keys = DriveKeys::open(drive_id, sealed.generation, key, &sealed.previous_keys)?;
        Ok(OpenedKeys { keys, name })
    }

    /// The generation after `current`, as the Coordinator keeps it, sealed to `agents` and
    /// wrapped under the newest Workspace Key this keeps, and the keys at that generation.
    /// `None` for an Agent, which has no Workspace Key to wrap it under.
    fn next(
        &self,
        drive_id: &[u8; 32],
        current: &OpenedKeys,
        agents: &[DriveAgent],
    ) -> Result<Option<(NewGeneration, DriveKeys)>> {
        let Opener::Member(member) = &self.0 else {
            return Ok(None);
        };
        let workspace_keys = member.keys();
        let (keys, previous_key) = current.keys.next(drive_id)?;
        let generation = keys.generation();
        let wrapped_key = workspace_keys.newest().wrap_drive_key(
            &KeyBinding {
                workspace_id: &member.workspace_id,
                generation,
            },
            drive_id,
            keys.newest(),
            &current.name,
        )?;
        let agents = agents
            .iter()
            .map(|agent| {
                Ok(SealedForAgent {
                    agent_id: agent.agent_id,
                    sealed_key: seal_drive_key(
                        &agent.public_key,
                        drive_id,
                        generation,
                        keys.newest(),
                        &current.name,
                    )?,
                })
            })
            .collect::<Result<_, slashfs_core::Error>>()?;
        Ok(Some((
            NewGeneration {
                generation,
                workspace_generation: workspace_keys.generation(),
                wrapped_key,
                previous_key,
                agents,
            },
            keys,
        )))
    }
}

/// Drive `drive_id`'s keys at its newest generation, fetched from `directory` and opened
/// with `opener`.
///
/// # Errors
///
/// Returns an error if the Coordinator fails or the keys don't open.
pub fn newest<D: HeadDirectory + ?Sized>(
    directory: &D,
    opener: &KeyOpener,
    drive_id: &[u8; 32],
) -> Result<DriveKeys> {
    let sealed = directory.sealed_keys(drive_id)?;
    opener.ensure(directory, sealed.workspace_generation)?;
    Ok(opener
        .open(drive_id, &sealed)
        .context("opening the Drive's newest keys")?
        .keys)
}

/// Drive `drive_id`'s keys at its newest generation, after making the next one if the Drive
/// needs it and `opener` is a Member's. A shared Workspace that needs a new Workspace Key gets
/// it first, and the new Drive Key is wrapped under it. Two apps doing this at once leave one
/// generation of each, which both use.
///
/// # Errors
///
/// Returns an error if the Coordinator fails, or the keys don't open or can't be sealed.
pub fn catch_up<D: HeadDirectory + ?Sized>(
    directory: &D,
    opener: &KeyOpener,
    drive_id: &[u8; 32],
) -> Result<DriveKeys> {
    let (keys, made) = make_newest(directory, opener, drive_id)?;
    if made && let Opener::Member(member) = &opener.0 {
        catch_up_others(directory, opener, &member.workspace_id, drive_id);
    }
    Ok(keys)
}

/// Makes the next generation of every Drive of `workspace_id` but `done` that needs one. A
/// Drive that fails is left for the next app to try, and the failure only logged.
fn catch_up_others<D: HeadDirectory + ?Sized>(
    directory: &D,
    opener: &KeyOpener,
    workspace_id: &str,
    done: &[u8; 32],
) {
    let others = match directory.drives_needing_generation(workspace_id) {
        Ok(ids) => ids,
        Err(error) => {
            tracing::warn!(
                error = format!("{error:#}"),
                "could not list the Workspace's Drives that need a new Drive Key Generation"
            );
            return;
        }
    };
    for other in others.iter().filter(|id| *id != done) {
        if let Err(error) = make_newest(directory, opener, other) {
            tracing::warn!(
                error = format!("{error:#}"),
                "could not make another Drive's new Drive Key Generation yet"
            );
        }
    }
}

/// As [`catch_up`], for Drive `drive_id` alone. Also returns whether this app made the
/// generation.
fn make_newest<D: HeadDirectory + ?Sized>(
    directory: &D,
    opener: &KeyOpener,
    drive_id: &[u8; 32],
) -> Result<(DriveKeys, bool)> {
    for _ in 0..MAKE_ATTEMPTS {
        let sealed = directory.sealed_keys(drive_id)?;
        opener.ensure(directory, sealed.workspace_generation)?;
        let current = opener
            .open(drive_id, &sealed)
            .context("opening the Drive's keys")?;
        if !sealed.needs_generation {
            return Ok((current.keys, false));
        }
        if let Opener::Member(member) = &opener.0 {
            member
                .catch_up(directory)
                .context("making a new Workspace Key")?;
        }
        let Some((next, keys)) = opener
            .next(drive_id, &current, &sealed.agents)
            .context("making a new Drive Key Generation")?
        else {
            return Ok((current.keys, false));
        };
        match directory.add_generation(drive_id, &next) {
            Ok(()) => {
                tracing::info!(
                    generation = next.generation,
                    "made a new Drive Key Generation"
                );
                return Ok((keys, true));
            }
            Err(error) => match error.downcast_ref::<CoordinatorError>() {
                // Another app made it first, or the Agents changed: read the Drive again.
                Some(CoordinatorError::OldGeneration(_) | CoordinatorError::AgentsChanged(_)) => {}
                _ => return Err(error.context("storing a new Drive Key Generation")),
            },
        }
    }
    Ok((newest(directory, opener, drive_id)?, false))
}
