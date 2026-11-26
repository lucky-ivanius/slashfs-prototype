//! Shared Workspaces (SPEC §5.8, ADR-0016), for the menu and its windows.
//!
//! [`Client::drives`] lists the Workspaces this Mac opens with the Drives. A shared
//! Workspace is a Clerk Organization: [`Client::create_workspace`] makes one whose first
//! Admin is the account, and [`Client::add_member`] adds an account by the email of its
//! slashfs account, for an Admin. A new Member reads and writes every Drive of the
//! Workspace, past versions included, which the app says before it adds them.

use std::sync::Arc;

use slashfs_client::workspaces::{self, Workspace};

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

    /// Adds the slashfs account whose email address is `email` as a Member of the shared
    /// Workspace `workspace_id`, which the account is an Admin of. The new Member reads and
    /// writes every Drive of the Workspace, past versions included.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::NotAdmin`] if the account is no Admin of the Workspace,
    /// [`ClientError::AccountNotFound`] if no slashfs account has this email,
    /// [`ClientError::AccountNotSetUp`] if it has never set slashfs up, and
    /// [`ClientError::Failed`] if this Mac opens no such Workspace, nobody is signed in, or
    /// the Coordinator or the Keychain fails. Nobody is added then.
    pub async fn add_member(&self, workspace_id: String, email: String) -> Result<(), ClientError> {
        let state = Arc::clone(&self.drives);
        Ok(on_thread(move || {
            state.with_directory(|directory, keys| {
                workspaces::add_member(directory, keys, &workspace_id, &email)
            })
        })
        .await??)
    }
}
