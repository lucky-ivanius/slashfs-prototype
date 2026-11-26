//! Shared Workspaces (SPEC §4.2, §5.1, ADR-0016): Clerk Organizations whose Members all read
//! and write all their Drives.
//!
//! - [`create`] makes one: the Clerk Organization, whose first Admin is the account, then a
//!   new Workspace Key sealed with HPKE to the account's own public key, for the
//!   Organization's ID at the first Drive Key Generation.
//! - [`add_member`] adds an account by the email of its slashfs account, for an Admin: it
//!   looks the account's public key up, seals the Workspace Key to it, and the Coordinator
//!   makes the account a Member in Clerk. The new Member can read the Workspace's whole
//!   history, past versions included (ADR-0017).
//!
//! Each Member's Mac opens the Workspace Key sealed to it with the account key pair its
//! Master Key gives, and then the Drive Keys wrapped under it, as for the personal
//! Workspace ([`crate::drives`]). Who is a Member is Clerk's to say; the Coordinator asks
//! Clerk and hands the sealed key only to a Member.
//!
//! The failures a front end words itself come as a [`WorkspaceError`] inside the
//! [`anyhow::Error`].

use anyhow::{Context, Result};
use slashfs_core::coordinator::CoordinatorError;
use slashfs_core::crypto::WorkspaceKey;
use slashfs_core::crypto::member::seal_workspace_key;

use crate::drives::{self, DriveDirectory, FIRST_GENERATION, NameProblem};
use crate::keys::MasterKeys;

/// The longest Workspace name, in characters.
const MAX_NAME_CHARS: usize = 64;

/// One of the account's Workspaces, as this Mac opens it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// The Workspace ID: the account's Clerk user ID for the personal Workspace, the Clerk
    /// Organization's ID for a shared one.
    pub id: String,
    /// A shared Workspace's name, as Clerk has it. `None` for the personal Workspace, which
    /// a front end names itself.
    pub name: Option<String>,
    /// Whether it is the account's personal Workspace.
    pub personal: bool,
    /// Whether the account is one of its Admins, who add Members and Agents.
    pub admin: bool,
}

/// Why something about a Workspace failed, for a front end to tell apart. The CLI shows its
/// message as it is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceError {
    /// The name can't be a Workspace's name.
    #[error("{name:?} can't be a Workspace name: {problem}")]
    InvalidName {
        /// The name the user gave.
        name: String,
        /// What is wrong with it.
        problem: NameProblem,
    },
    /// Clerk doesn't let the account make shared Workspaces yet, as in the alpha.
    #[error("shared Workspaces are not open yet")]
    WorkspacesOff,
    /// The account is no Admin of the Workspace, so it can't add Members or Agents.
    #[error("only the Workspace's Admins can do this")]
    NotAdmin,
    /// The Workspace is not one this Mac opens: the account is no Member of it, or no Admin
    /// has sealed its key to the account yet.
    #[error("this Workspace is not one of yours on this Mac")]
    NoSuchWorkspace,
    /// No slashfs account has this email address.
    #[error("no slashfs account has this email address")]
    AccountNotFound,
    /// The account with this email has never set slashfs up, so it has no public key yet.
    #[error("this account hasn't set slashfs up yet; they need to sign in to slashfs first")]
    AccountNotSetUp,
}

/// Checks a name can be a shared Workspace's name: 1 to 64 characters, with no control
/// characters and no space at either end.
///
/// # Errors
///
/// Returns a [`WorkspaceError::InvalidName`] saying what is wrong with the name.
pub fn check_name(name: &str) -> Result<()> {
    let problem = if name.is_empty() {
        Some(NameProblem::Empty)
    } else if name.chars().count() > MAX_NAME_CHARS {
        Some(NameProblem::TooLong)
    } else if name.trim() != name {
        Some(NameProblem::EdgeSpace)
    } else if name.chars().any(char::is_control) {
        Some(NameProblem::ControlCharacter)
    } else {
        None
    };
    match problem {
        Some(problem) => Err(WorkspaceError::InvalidName {
            name: name.to_string(),
            problem,
        }
        .into()),
        None => Ok(()),
    }
}

/// Makes a shared Workspace called `name`, whose first Admin is the account, with a new
/// Workspace Key sealed to the account's own public key. The account must be set up on this
/// Mac.
///
/// # Errors
///
/// Returns [`WorkspaceError::InvalidName`] for a bad name, [`WorkspaceError::WorkspacesOff`]
/// while Clerk lets the account make none, or an error if this Mac has no Master Key or the
/// Coordinator or the secret store fails.
pub fn create(directory: &dyn DriveDirectory, keys: &MasterKeys, name: &str) -> Result<Workspace> {
    check_name(name)?;
    let listing = directory.list()?;
    let master = keys.load(&listing.user_id)?.ok_or_else(|| {
        anyhow::anyhow!("slashfs is not set up on this Mac yet; make or recover a Drive first")
    })?;
    let id = directory
        .create_shared_workspace(name)
        .map_err(|e| refused(e, "making the Workspace"))?;
    let key = WorkspaceKey::generate();
    let sealed = seal_workspace_key(&master.account_public_key(), &id, FIRST_GENERATION, &key)
        .context("sealing the Workspace Key")?;
    directory
        .set_up_shared_workspace(&id, &sealed)
        .map_err(|e| refused(e, "setting the Workspace up"))?;
    Ok(Workspace {
        id,
        name: Some(name.to_string()),
        personal: false,
        admin: true,
    })
}

/// Adds the slashfs account whose email address is `email` as a Member of the shared
/// Workspace `workspace_id`, which the account is an Admin of: seals the Workspace Key to the
/// account's public key, and the Coordinator makes it a Member in Clerk. The new Member reads
/// and writes every Drive of the Workspace, past versions included.
///
/// # Errors
///
/// Returns [`WorkspaceError::NoSuchWorkspace`] if this Mac opens no shared Workspace with that
/// ID, [`WorkspaceError::NotAdmin`] if the account is no Admin of it,
/// [`WorkspaceError::AccountNotFound`] or [`WorkspaceError::AccountNotSetUp`] for the account
/// to add, or an error if the Coordinator or the secret store fails. Nobody is added then.
pub fn add_member(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    workspace_id: &str,
    email: &str,
) -> Result<()> {
    let unlocked = drives::unlock(directory, keys)?;
    let workspace = unlocked
        .shared
        .iter()
        .find(|w| w.id == workspace_id)
        .ok_or(WorkspaceError::NoSuchWorkspace)?;
    if !workspace.admin {
        return Err(WorkspaceError::NotAdmin.into());
    }
    let account = directory
        .find_account(workspace_id, email.trim())
        .map_err(|e| refused(e, "looking the account up"))?;
    let sealed = seal_workspace_key(
        &account.public_key,
        workspace_id,
        workspace.generation,
        workspace.key(),
    )
    .context("sealing the Workspace Key")?;
    directory
        .add_member(
            workspace_id,
            &account.user_id,
            workspace.generation,
            &sealed,
        )
        .map_err(|e| refused(e, "adding the Member"))
}

/// `error`, with the [`WorkspaceError`] a Coordinator refusal stands for, and what was being
/// done.
fn refused(error: anyhow::Error, doing: &str) -> anyhow::Error {
    let known = match error.downcast_ref::<CoordinatorError>() {
        Some(CoordinatorError::WorkspacesOff(_)) => Some(WorkspaceError::WorkspacesOff),
        Some(CoordinatorError::NotAdmin(_)) => Some(WorkspaceError::NotAdmin),
        Some(CoordinatorError::WorkspaceNotFound(_)) => Some(WorkspaceError::NoSuchWorkspace),
        Some(CoordinatorError::AccountNotFound(_)) => Some(WorkspaceError::AccountNotFound),
        Some(CoordinatorError::AccountNotSetUp(_)) => Some(WorkspaceError::AccountNotSetUp),
        _ => None,
    };
    match known {
        Some(known) => error.context(known),
        None => error.context(doing.to_string()),
    }
}
