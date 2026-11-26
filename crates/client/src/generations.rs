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
//! A [`KeyOpener`] is what opens a Drive's keys on this device: the Workspace Key for a
//! Member, the Agent's secret key for an Agent. It exists only in RAM, like the keys it
//! opens.

use std::sync::Arc;

use anyhow::{Context, Result};
use slashfs_core::coordinator::{
    AgentDriveRecord, CoordinatorError, DriveAgent, DriveRecord, NewGeneration, SealedForAgent,
};
use slashfs_core::crypto::agent::{AgentSecretKey, seal_drive_key};
use slashfs_core::crypto::{DriveKeys, KeyBinding, UnwrappedDriveKey, WorkspaceKey};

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
    /// A Member's, with the Workspace's Workspace Key.
    Member {
        workspace_id: String,
        key: Arc<WorkspaceKey>,
    },
    /// An Agent's, with its secret key.
    Agent(Arc<AgentSecretKey>),
}

impl std::fmt::Debug for KeyOpener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Opener::Member { .. } => "KeyOpener::Member(..)",
            Opener::Agent(_) => "KeyOpener::Agent(..)",
        })
    }
}

impl KeyOpener {
    /// A Member's, for the Drives of Workspace `workspace_id`, whose Workspace Key is `key`.
    pub(crate) fn member(workspace_id: &str, key: Arc<WorkspaceKey>) -> Self {
        Self(Opener::Member {
            workspace_id: workspace_id.to_string(),
            key,
        })
    }

    /// An Agent's, with its secret key.
    pub(crate) fn agent(key: Arc<AgentSecretKey>) -> Self {
        Self(Opener::Agent(key))
    }

    /// Whether it is a Member's, which can make a new generation.
    #[must_use]
    pub fn is_member(&self) -> bool {
        matches!(self.0, Opener::Member { .. })
    }

    /// Opens Drive `drive_id`'s keys as the Coordinator keeps them for this caller.
    ///
    /// # Errors
    ///
    /// Returns [`slashfs_core::Error::Decrypt`] if the newest key doesn't open for this
    /// Drive at its generation, or the chain of previous keys doesn't open under it.
    pub fn open(&self, drive_id: &[u8; 32], sealed: &SealedKeys) -> Result<OpenedKeys> {
        let UnwrappedDriveKey { key, name } = match &self.0 {
            Opener::Member { workspace_id, key } => key.unwrap_drive_key(
                &KeyBinding {
                    workspace_id,
                    generation: sealed.generation,
                },
                drive_id,
                &sealed.key,
            )?,
            Opener::Agent(secret) => {
                secret.open_drive_key(drive_id, sealed.generation, &sealed.key)?
            }
        };
        let keys = DriveKeys::open(drive_id, sealed.generation, key, &sealed.previous_keys)?;
        Ok(OpenedKeys { keys, name })
    }

    /// The generation after `current`, as the Coordinator keeps it, sealed to `agents`, and
    /// the keys at that generation. `None` for an Agent, which has no Workspace Key to wrap
    /// it under.
    fn next(
        &self,
        drive_id: &[u8; 32],
        current: &OpenedKeys,
        agents: &[DriveAgent],
    ) -> Result<Option<(NewGeneration, DriveKeys)>> {
        let Opener::Member { workspace_id, key } = &self.0 else {
            return Ok(None);
        };
        let (keys, previous_key) = current.keys.next(drive_id)?;
        let generation = keys.generation();
        let wrapped_key = key.wrap_drive_key(
            &KeyBinding {
                workspace_id,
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
    Ok(opener
        .open(drive_id, &sealed)
        .context("opening the Drive's newest keys")?
        .keys)
}

/// Drive `drive_id`'s keys at its newest generation, after making the next one if the Drive
/// needs it and `opener` is a Member's. Two apps doing this at once leave one generation,
/// which both return.
///
/// # Errors
///
/// Returns an error if the Coordinator fails, or the keys don't open or can't be sealed.
pub fn catch_up<D: HeadDirectory + ?Sized>(
    directory: &D,
    opener: &KeyOpener,
    drive_id: &[u8; 32],
) -> Result<DriveKeys> {
    for _ in 0..MAKE_ATTEMPTS {
        let sealed = directory.sealed_keys(drive_id)?;
        let current = opener
            .open(drive_id, &sealed)
            .context("opening the Drive's keys")?;
        if !sealed.needs_generation {
            return Ok(current.keys);
        }
        let Some((next, keys)) = opener
            .next(drive_id, &current, &sealed.agents)
            .context("making a new Drive Key Generation")?
        else {
            return Ok(current.keys);
        };
        match directory.add_generation(drive_id, &next) {
            Ok(()) => {
                tracing::info!(
                    generation = next.generation,
                    "made a new Drive Key Generation"
                );
                return Ok(keys);
            }
            Err(error) => match error.downcast_ref::<CoordinatorError>() {
                // Another app made it first, or the Agents changed: read the Drive again.
                Some(CoordinatorError::OldGeneration(_) | CoordinatorError::AgentsChanged(_)) => {}
                _ => return Err(error.context("storing a new Drive Key Generation")),
            },
        }
    }
    newest(directory, opener, drive_id)
}
