//! The Agents window (SPEC §5.8, ADR-0018), for an Admin.
//!
//! [`Client::agents`] lists the Admin's Agents, each with its Drives, their access and when
//! it last connected. [`Client::create_agent`] makes one for chosen Drives and returns its
//! token, which the app shows once, with Copy, and keeps nowhere. [`Client::remove_agent`]
//! removes one: its token stops working on its next call.

use std::sync::Arc;
use std::time::SystemTime;

use slashfs_client::agents;
use slashfs_core::coordinator::DriveAccess;

use crate::drives::{hex, parse_drive_id};
use crate::{Client, ClientError, on_thread};

/// What an Agent may do with one of its Drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AgentAccess {
    /// Read and change it.
    ReadWrite,
    /// Only read it.
    ReadOnly,
}

impl From<DriveAccess> for AgentAccess {
    fn from(access: DriveAccess) -> Self {
        match access {
            DriveAccess::ReadWrite => Self::ReadWrite,
            DriveAccess::ReadOnly => Self::ReadOnly,
        }
    }
}

impl From<AgentAccess> for DriveAccess {
    fn from(access: AgentAccess) -> Self {
        match access {
            AgentAccess::ReadWrite => Self::ReadWrite,
            AgentAccess::ReadOnly => Self::ReadOnly,
        }
    }
}

/// One Drive an Agent uses.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentDriveInfo {
    /// The Drive's ID, in lowercase hex.
    pub drive_id: String,
    /// The Drive's name, if this Mac opens it.
    pub name: Option<String>,
    /// What the Agent may do with it.
    pub access: AgentAccess,
}

/// One of the Admin's Agents.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentInfo {
    /// The Agent's ID, in lowercase hex.
    pub id: String,
    /// The Workspace it belongs to.
    pub workspace_id: String,
    /// What the Admin called it.
    pub name: String,
    /// Its Drives, in the order it was given them.
    pub drives: Vec<AgentDriveInfo>,
    /// When it was made.
    pub created_at: SystemTime,
    /// When it last connected, to the minute, if it has.
    pub last_connected_at: Option<SystemTime>,
}

impl From<agents::Agent> for AgentInfo {
    fn from(agent: agents::Agent) -> Self {
        Self {
            id: hex(&agent.id),
            workspace_id: agent.workspace_id,
            name: agent.name,
            drives: agent
                .drives
                .into_iter()
                .map(|d| AgentDriveInfo {
                    drive_id: hex(&d.drive_id),
                    name: d.name,
                    access: d.access.into(),
                })
                .collect(),
            created_at: agent.created_at,
            last_connected_at: agent.last_connected_at,
        }
    }
}

/// A Drive to make an Agent for, and its access.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentDriveChoice {
    /// The Drive's ID, in lowercase hex.
    pub drive_id: String,
    /// What the Agent may do with it.
    pub access: AgentAccess,
}

/// A new Agent, and its token. The token exists only here: the app shows it once and keeps
/// it nowhere. `Debug` output leaves it out.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct CreatedAgent {
    /// The Agent.
    pub agent: AgentInfo,
    /// Its token, to set as `SLASHFS_AGENT_TOKEN` in the sandbox.
    pub token: String,
}

impl std::fmt::Debug for CreatedAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedAgent")
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
}

#[uniffi::export]
impl Client {
    /// The Agents of every Workspace the account is an Admin of.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if nobody is signed in, or the Coordinator or the
    /// Keychain fails.
    pub async fn agents(&self) -> Result<Vec<AgentInfo>, ClientError> {
        let state = Arc::clone(&self.drives);
        let listed = on_thread(move || {
            state.with_directory(|directory, keys| agents::list(directory, keys))
        })
        .await??;
        Ok(listed.into_iter().map(AgentInfo::from).collect())
    }

    /// Makes an Agent called `name` for `drives`, and returns it with its token.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::AgentNameInvalid`] for a name it can't have,
    /// [`ClientError::AgentNeedsDrives`] if no Drive is chosen,
    /// [`ClientError::AgentDrivesInSeveralWorkspaces`] if the Drives are in several
    /// Workspaces, [`ClientError::NotAdmin`] if the account is no Admin of their Workspace,
    /// and [`ClientError::Failed`] if a Drive is not one this Mac opens, nobody is signed
    /// in, or the Coordinator or the Keychain fails. Nothing is made then.
    pub async fn create_agent(
        &self,
        name: String,
        drives: Vec<AgentDriveChoice>,
    ) -> Result<CreatedAgent, ClientError> {
        let choices = drives
            .iter()
            .map(|d| Ok((parse_drive_id(&d.drive_id)?, d.access.into())))
            .collect::<Result<Vec<_>, ClientError>>()?;
        let state = Arc::clone(&self.drives);
        let created = on_thread(move || {
            state.with_directory(|directory, keys| agents::create(directory, keys, &name, &choices))
        })
        .await??;
        Ok(CreatedAgent {
            agent: created.agent.into(),
            token: created.token.expose(),
        })
    }

    /// Removes the Agent `agent_id` of `workspace_id`. Its token stops working at once.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the Workspace has no such Agent, nobody is signed
    /// in, or the Coordinator fails.
    pub async fn remove_agent(
        &self,
        workspace_id: String,
        agent_id: String,
    ) -> Result<(), ClientError> {
        let id = parse_agent_id(&agent_id)?;
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || {
            state.with_directory(|directory, _| agents::remove(directory, &workspace_id, &id))
        })
        .await??)
    }
}

/// An Agent ID from its lowercase hex.
fn parse_agent_id(text: &str) -> Result<[u8; 16], ClientError> {
    let invalid = || ClientError::Failed {
        detail: format!("{text:?} is not an Agent ID"),
    };
    if text.len() != 32 || !text.is_ascii() {
        return Err(invalid());
    }
    let mut id = [0u8; 16];
    for (i, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).map_err(|_| invalid())?;
    }
    Ok(id)
}
