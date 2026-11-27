//! Shared Workspaces (SPEC §4.2, §5.1, ADR-0016): Clerk Organizations whose Members all read
//! and write all their Drives.
//!
//! - [`create`] makes one: the Clerk Organization, whose first Admin is the account, then a
//!   new Workspace Key sealed with HPKE to the account's own public key, for the
//!   Organization's ID at the first Drive Key Generation.
//! - [`invite`] invites an email address, for an Admin. The Coordinator answers the same
//!   whether or not an account has it, so nothing is learned about who uses slashfs
//!   (ADR-0022).
//! - [`invitations`] lists the invitations waiting for the account, each with the Workspace's
//!   name and who sent it, and nothing else of the Workspace. [`accept`] makes the account a
//!   Member in Clerk, and [`decline`] forgets the invitation.
//! - Once a Member accepts, the first Admin's app to list the Drives ([`crate::drives::list`])
//!   seals the Workspace Key to their public key, as apps catch up on a new generation
//!   (ADR-0017). The new Member can read the Workspace's whole history, past versions
//!   included.
//!
//! Each Member's Mac opens the Workspace Key sealed to it with the account key pair its
//! Master Key gives, and then the Drive Keys wrapped under it, as for the personal
//! Workspace ([`crate::drives`]). Who is a Member is Clerk's to say; the Coordinator asks
//! Clerk and hands the sealed key only to a Member.
//!
//! The failures a front end words itself come as a [`WorkspaceError`] inside the
//! [`anyhow::Error`].

use anyhow::{Context, Result};
use slashfs_core::coordinator::{CoordinatorError, WorkspaceMember};
use slashfs_core::crypto::WorkspaceKey;
use slashfs_core::crypto::member::seal_workspace_key;

use crate::drives::{self, DriveDirectory, FIRST_GENERATION, Listing, NameProblem, Unlocked};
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

/// An invitation to a shared Workspace, as the invited account sees it before it accepts:
/// nothing of the Workspace but its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    /// The Workspace's ID, which [`accept`] and [`decline`] take.
    pub workspace_id: String,
    /// The Workspace's name when the invitation was sent.
    pub workspace_name: String,
    /// The name of the Admin who sent it, or their email address when Clerk has no name for
    /// them. `None` if Clerk has neither.
    pub invited_by_name: Option<String>,
    /// When it was sent, in milliseconds since the Unix epoch.
    pub invited_at_ms: u64,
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
    /// The email address has as many invitations waiting as it may keep.
    #[error("this email address has too many invitations waiting")]
    TooManyInvitations,
    /// There is no invitation to this Workspace for the account, or it was declined.
    #[error("there is no invitation to this Workspace for you")]
    NoSuchInvitation,
    /// The account hasn't set slashfs up yet, so no Workspace Key could be sealed to it.
    #[error("set slashfs up on this Mac before you join a Workspace")]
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

/// Invites `email` to the shared Workspace `workspace_id`, which the account is an Admin
/// of. It succeeds the same whether or not a slashfs account has `email`, and adds nobody:
/// the person must accept it in their app.
///
/// # Errors
///
/// Returns [`WorkspaceError::NoSuchWorkspace`] if this Mac opens no shared Workspace with that
/// ID, [`WorkspaceError::NotAdmin`] if the account is no Admin of it,
/// [`WorkspaceError::TooManyInvitations`], or an error if the Coordinator or the secret store
/// fails.
pub fn invite(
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
    directory
        .invite(workspace_id, email.trim())
        .map_err(|e| refused(e, "sending the invitation"))
}

/// The invitations to shared Workspaces waiting for the account, oldest first.
///
/// # Errors
///
/// Returns an error if the Coordinator fails.
pub fn invitations(directory: &dyn DriveDirectory) -> Result<Vec<Invitation>> {
    let mut invitations: Vec<Invitation> = directory
        .invitations()
        .context("reading your invitations")?
        .into_iter()
        .map(|i| Invitation {
            workspace_id: i.workspace_id,
            workspace_name: i.name,
            invited_by_name: i.invited_by_name,
            invited_at_ms: i.invited_at_ms,
        })
        .collect();
    invitations.sort_by_key(|i| i.invited_at_ms);
    Ok(invitations)
}

/// Accepts the account's invitation to the shared Workspace `workspace_id`. The account is a
/// Member from then on, and its Drives open on this Mac once an Admin's app seals the
/// Workspace Key to it.
///
/// # Errors
///
/// Returns [`WorkspaceError::NoSuchInvitation`] if there is no such invitation,
/// [`WorkspaceError::AccountNotSetUp`] before slashfs is set up for the account, or an error
/// if the Coordinator fails. The account joins nothing then.
pub fn accept(directory: &dyn DriveDirectory, workspace_id: &str) -> Result<()> {
    directory
        .accept_invitation(workspace_id)
        .map_err(|e| refused(e, "accepting the invitation"))
}

/// Declines the account's invitation to the shared Workspace `workspace_id`, which is then
/// forgotten. Declining one that isn't there changes nothing.
///
/// # Errors
///
/// Returns an error if the Coordinator fails.
pub fn decline(directory: &dyn DriveDirectory, workspace_id: &str) -> Result<()> {
    directory
        .decline_invitation(workspace_id)
        .map_err(|e| refused(e, "declining the invitation"))
}

/// The Members waiting for the Workspace Key of each shared Workspace in `listing` the
/// account is an Admin of, by Workspace ID.
pub(crate) fn joined(listing: &Listing) -> Vec<(String, Vec<WorkspaceMember>)> {
    listing
        .workspaces
        .iter()
        .filter(|w| !w.personal && w.admin && !w.new_members.is_empty())
        .map(|w| (w.workspace_id.clone(), w.new_members.clone()))
        .collect()
}

/// Seals the Workspace Key of each shared Workspace in `joined` that `unlocked` opens to each
/// of its Members who joined, at its generation, and keeps it at the Coordinator, which keeps
/// the first Admin's seal. A seal that fails is left for the next listing, and only logged.
pub(crate) fn seal_for_joined(
    directory: &dyn DriveDirectory,
    unlocked: &Unlocked,
    joined: &[(String, Vec<WorkspaceMember>)],
) {
    for (workspace_id, members) in joined {
        let Some(workspace) = unlocked.shared.iter().find(|w| &w.id == workspace_id) else {
            continue;
        };
        for member in members {
            let sealed = seal_workspace_key(
                &member.public_key,
                workspace_id,
                workspace.generation,
                workspace.key(),
            )
            .map_err(anyhow::Error::from)
            .and_then(|sealed| {
                directory.seal_for_member(
                    workspace_id,
                    &member.user_id,
                    workspace.generation,
                    &sealed,
                )
            });
            match sealed {
                Ok(()) => tracing::info!("sealed the Workspace Key to a Member who joined"),
                Err(error) => tracing::warn!(
                    error = format!("{error:#}"),
                    "could not seal the Workspace Key to a Member who joined yet"
                ),
            }
        }
    }
}

/// `error`, with the [`WorkspaceError`] a Coordinator refusal stands for, and what was being
/// done.
fn refused(error: anyhow::Error, doing: &str) -> anyhow::Error {
    let known = match error.downcast_ref::<CoordinatorError>() {
        Some(CoordinatorError::WorkspacesOff(_)) => Some(WorkspaceError::WorkspacesOff),
        Some(CoordinatorError::NotAdmin(_)) => Some(WorkspaceError::NotAdmin),
        Some(CoordinatorError::WorkspaceNotFound(_)) => Some(WorkspaceError::NoSuchWorkspace),
        Some(CoordinatorError::TooManyInvitations(_)) => Some(WorkspaceError::TooManyInvitations),
        Some(CoordinatorError::InvitationNotFound(_)) => Some(WorkspaceError::NoSuchInvitation),
        Some(CoordinatorError::AccountNotSetUp(_)) => Some(WorkspaceError::AccountNotSetUp),
        _ => None,
    };
    match known {
        Some(known) => error.context(known),
        None => error.context(doing.to_string()),
    }
}
