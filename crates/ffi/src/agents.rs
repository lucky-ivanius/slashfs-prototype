use std::sync::Arc;
use std::time::SystemTime;

use slashfs_client::agents;
use slashfs_core::coordinator::DriveAccess;

use crate::drives::{hex, parse_drive_id};
use crate::{Client, ClientError, on_thread};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AgentAccess {
    ReadWrite,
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

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentDriveInfo {
    pub drive_id: String,
    pub name: Option<String>,
    pub access: AgentAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentInfo {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    pub drives: Vec<AgentDriveInfo>,
    pub created_at: SystemTime,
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

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentDriveChoice {
    pub drive_id: String,
    pub access: AgentAccess,
}

/// A new Agent and its token. Show the token once and keep it nowhere. `Debug` leaves it out
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct CreatedAgent {
    pub agent: AgentInfo,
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
    pub async fn agents(&self) -> Result<Vec<AgentInfo>, ClientError> {
        let state = Arc::clone(&self.drives);
        let listed = on_thread(move || {
            state.with_directory(|directory, keys| agents::list(directory, keys))
        })
        .await??;
        Ok(listed.into_iter().map(AgentInfo::from).collect())
    }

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

    /// Removes the Agent. Its token stops working at once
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
