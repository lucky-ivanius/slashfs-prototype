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

const MAKE_ATTEMPTS: u32 = 3;

/// A Drive's keys as the Coordinator keeps them for one caller: the newest wrapped or sealed,
/// and each older one encrypted under the one after it
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedKeys {
    pub generation: u32,
    pub workspace_generation: u32,
    pub key: Vec<u8>,
    pub previous_keys: Vec<Vec<u8>>,
    pub needs_generation: bool,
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

#[derive(Debug, Clone)]
pub struct OpenedKeys {
    pub keys: DriveKeys,
    pub name: String,
}

/// What opens a Drive's keys on this device: the Workspace Keys for a Member, the secret key
/// for an Agent. It lives only in RAM, and `Debug` leaves it out
#[derive(Clone)]
pub struct KeyOpener(Opener);

#[derive(Clone)]
enum Opener {
    Member(Arc<MemberKeys>),
    Agent(Arc<AgentSecretKey>),
}

struct MemberKeys {
    workspace_id: String,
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

    fn keep(&self, keys: WorkspaceKeys) {
        let mut kept = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if keys.generation() >= kept.generation() {
            *kept = keys;
        }
    }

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
                    Some(
                        CoordinatorError::OldGeneration(_) | CoordinatorError::MembersChanged(_),
                    ) => {}
                    _ => return Err(error.context("storing a new Workspace Key")),
                },
            }
        }
        self.refresh(directory).map(|_| ())
    }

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

    pub(crate) fn agent(key: Arc<AgentSecretKey>) -> Self {
        Self(Opener::Agent(key))
    }

    #[must_use]
    pub fn is_member(&self) -> bool {
        matches!(self.0, Opener::Member(_))
    }

    fn ensure<D: HeadDirectory + ?Sized>(&self, directory: &D, generation: u32) -> Result<()> {
        match &self.0 {
            Opener::Member(member) => member.ensure(directory, generation),
            Opener::Agent(_) => Ok(()),
        }
    }

    pub fn open(&self, drive_id: &[u8; 32], sealed: &SealedKeys) -> Result<OpenedKeys> {
        let UnwrappedDriveKey { key, name } = match &self.0 {
            Opener::Member(member) => {
                let keys = member.keys();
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

/// Fetches Drive `drive_id`'s keys at its newest generation from `directory` and opens them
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

/// As [`newest`], but first makes the next generation if the Drive needs one and `opener` is a
/// Member's. Two apps doing this at once leave one generation, which both use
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
                Some(CoordinatorError::OldGeneration(_) | CoordinatorError::AgentsChanged(_)) => {}
                _ => return Err(error.context("storing a new Drive Key Generation")),
            },
        }
    }
    Ok((newest(directory, opener, drive_id)?, false))
}
