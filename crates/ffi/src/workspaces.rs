//! Shared Workspaces (SPEC §5.8, ADR-0016), for the menu and its windows.
//!
//! [`Client::drives`] lists the Workspaces this Mac opens with the Drives. A shared
//! Workspace is a Clerk Organization: [`Client::create_workspace`] makes one whose first
//! Admin is the account, and [`Client::invite_member`] invites an email address, for an
//! Admin, with the same answer whether or not an account has it (ADR-0022). The invited
//! account sees it in [`DriveList::invitations`](crate::DriveList::invitations), with the
//! Workspace's name and who sent it, and calls [`Client::accept_invitation`] or
//! [`Client::decline_invitation`]. Once it accepts, the first Admin's app to list the Drives
//! seals the Workspace Key to it. A new Member reads and writes every Drive of the
//! Workspace, past versions included, which the app says before they accept.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slashfs_client::workspaces::{self, Invitation, Workspace};

use crate::{Client, ClientError, on_thread};

/// One of the account's Workspaces, as this Mac opens it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceInfo {
    /// The Workspace ID: the account's Clerk user ID for the personal Workspace, a Clerk
    /// Organization ID for a shared one.
    pub id: String,
    /// A shared Workspace's name. `None` for the personal Workspace, which the app names.
    pub name: Option<String>,
    /// Whether it is the account's personal Workspace.
    pub personal: bool,
    /// Whether the account is one of its Admins, who add its Members and Agents.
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

/// An invitation to a shared Workspace, as the invited account sees it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct InvitationInfo {
    /// The Workspace's ID, which accepting or declining takes.
    pub workspace_id: String,
    /// The Workspace's name.
    pub workspace_name: String,
    /// The name of the Admin who sent it, or their email address when they have no name.
    pub invited_by_name: Option<String>,
    /// When it was sent.
    pub invited_at: SystemTime,
}

impl From<Invitation> for InvitationInfo {
    fn from(invitation: Invitation) -> Self {
        Self {
            workspace_id: invitation.workspace_id,
            workspace_name: invitation.workspace_name,
            invited_by_name: invitation.invited_by_name,
            invited_at: UNIX_EPOCH + Duration::from_millis(invitation.invited_at_ms),
        }
    }
}

#[uniffi::export]
impl Client {
    /// Makes a shared Workspace called `name`, whose first Admin is the account, and
    /// returns it. It has no Drives yet.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::WorkspaceNameInvalid`] for a name it can't have,
    /// [`ClientError::WorkspacesOff`] while the account may make none, and
    /// [`ClientError::Failed`] if this Mac isn't set up, nobody is signed in, or the
    /// Coordinator or the Keychain fails. Nothing is made then.
    pub async fn create_workspace(&self, name: String) -> Result<WorkspaceInfo, ClientError> {
        let state = Arc::clone(&self.drives);
        let made = on_thread(move || {
            state.with_directory(|directory, keys| workspaces::create(directory, keys, &name))
        })
        .await??;
        Ok(made.into())
    }

    /// Invites `email` to the shared Workspace `workspace_id`, which the account is an
    /// Admin of. It succeeds the same whether or not a slashfs account has `email`, and adds
    /// nobody until they accept.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::NotAdmin`] if the account is no Admin of the Workspace,
    /// [`ClientError::TooManyInvitations`], and [`ClientError::Failed`] if this Mac opens no
    /// such Workspace, nobody is signed in, or the Coordinator or the Keychain fails.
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

    /// Accepts the account's invitation to the shared Workspace `workspace_id`. Its Drives
    /// show once an Admin's app seals the Workspace Key to the account.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::InvitationNotFound`] if there is no such invitation any more,
    /// [`ClientError::AccountNotSetUp`] before slashfs is set up for the account, and
    /// [`ClientError::Failed`] if nobody is signed in or the Coordinator fails.
    pub async fn accept_invitation(&self, workspace_id: String) -> Result<(), ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || {
            state.with_directory(|directory, _| workspaces::accept(directory, &workspace_id))
        })
        .await??)
    }

    /// Declines the account's invitation to the shared Workspace `workspace_id`, which is
    /// then gone.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if nobody is signed in or the Coordinator fails.
    pub async fn decline_invitation(&self, workspace_id: String) -> Result<(), ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || {
            state.with_directory(|directory, _| workspaces::decline(directory, &workspace_id))
        })
        .await??)
    }
}
