use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slashfs_client::workspaces::{self, Invitation, Workspace};

use crate::{Client, ClientError, on_thread};

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceInfo {
    /// The account's Clerk user ID for the personal Workspace, a Clerk Organization ID for a
    /// shared one
    pub id: String,
    pub name: Option<String>,
    pub personal: bool,
    pub admin: bool,
}

impl From<Workspace> for WorkspaceInfo {
    fn from(workspace: Workspace) -> Self {
        Self {
            id: workspace.id,
            name: workspace.name,
            personal: workspace.personal,
            admin: workspace.admin,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct InvitationInfo {
    pub workspace_id: String,
    pub workspace_name: String,
    pub invited_by_name: Option<String>,
    pub invited_at: SystemTime,
    pub accept_url: Option<String>,
}

impl From<Invitation> for InvitationInfo {
    fn from(invitation: Invitation) -> Self {
        Self {
            workspace_id: invitation.workspace_id,
            workspace_name: invitation.workspace_name,
            invited_by_name: invitation.invited_by_name,
            invited_at: UNIX_EPOCH + Duration::from_millis(invitation.invited_at_ms),
            accept_url: invitation.accept_url,
        }
    }
}

#[uniffi::export]
impl Client {
    pub async fn create_workspace(&self, name: String) -> Result<WorkspaceInfo, ClientError> {
        let state = Arc::clone(&self.drives);
        let made = on_thread(move || {
            state.with_directory(|directory, keys| workspaces::create(directory, keys, &name))
        })
        .await??;
        Ok(made.into())
    }

    /// Succeeds the same whether or not an account has `email`, and adds nobody until they
    /// accept
    pub async fn invite_member(
        &self,
        workspace_id: String,
        email: String,
    ) -> Result<(), ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || {
            state.with_directory(|directory, keys| {
                workspaces::invite(directory, keys, &workspace_id, &email)
            })
        })
        .await??)
    }

    pub async fn decline_invitation(&self, workspace_id: String) -> Result<(), ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || {
            state.with_directory(|directory, _| workspaces::decline(directory, &workspace_id))
        })
        .await??)
    }
}
