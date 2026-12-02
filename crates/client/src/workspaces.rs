use anyhow::{Context, Result};
use slashfs_core::coordinator::{CoordinatorError, WorkspaceMember};
use slashfs_core::crypto::WorkspaceKey;
use slashfs_core::crypto::member::seal_workspace_key;

use crate::drives::{self, DriveDirectory, FIRST_GENERATION, Listing, NameProblem, Unlocked};
use crate::keys::MasterKeys;
use crate::reference::{self, Candidate, Kind, ReferenceError};

const MAX_NAME_CHARS: usize = 64;

/// The Slug of every account's personal Workspace
pub const PERSONAL_SLUG: &str = "personal";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub id: String,
    pub name: Option<String>,
    pub personal: bool,
    pub admin: bool,
}

impl Workspace {
    /// [`PERSONAL_SLUG`] for the personal Workspace. A shared Workspace's comes from its name, and
    /// is never [`PERSONAL_SLUG`]
    #[must_use]
    pub fn slug(&self) -> Option<String> {
        if self.personal {
            return Some(PERSONAL_SLUG.to_string());
        }
        self.name
            .as_deref()
            .and_then(reference::slug)
            .filter(|slug| slug != PERSONAL_SLUG)
    }
}

/// The Workspace `reference` names among `workspaces`, by its whole ID or its Slug
///
/// # Errors
///
/// A [`ReferenceError`] if it names none of them, or is no ID or Slug at all
pub fn resolve<'a>(
    workspaces: &'a [Workspace],
    reference: &str,
) -> Result<&'a Workspace, ReferenceError> {
    reference::check(Kind::Workspace, reference)?;
    let candidates: Vec<Candidate> = workspaces
        .iter()
        .map(|w| Candidate {
            id: w.id.clone(),
            slug: w.slug(),
        })
        .collect();
    Ok(&workspaces[reference::resolve(Kind::Workspace, reference, &candidates)?])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    pub workspace_id: String,
    pub workspace_name: String,
    pub invited_by_name: Option<String>,
    pub invited_at_ms: u64,
    pub accept_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceError {
    #[error("{name:?} can't be a Workspace name: {problem}")]
    InvalidName { name: String, problem: NameProblem },
    #[error("shared Workspaces are not open yet")]
    WorkspacesOff,
    #[error("only the Workspace's Admins can do this")]
    NotAdmin,
    #[error("this Workspace is not one of yours on this Mac")]
    NoSuchWorkspace,
}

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

/// Makes a shared Workspace whose first Admin is the account, with a new Workspace Key sealed
/// to the account's own public key. Fails if this Mac has no Master Key yet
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

/// Invites `email`, for an Admin. It succeeds the same whether or not a slashfs account has
/// `email`, and adds nobody until the person accepts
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
            accept_url: i.accept_url,
        })
        .collect();
    invitations.sort_by_key(|i| i.invited_at_ms);
    Ok(invitations)
}

pub fn decline(directory: &dyn DriveDirectory, workspace_id: &str) -> Result<()> {
    directory
        .decline_invitation(workspace_id)
        .map_err(|e| refused(e, "declining the invitation"))
}

pub(crate) fn joined(listing: &Listing) -> Vec<(String, Vec<WorkspaceMember>)> {
    listing
        .workspaces
        .iter()
        .filter(|w| !w.personal && w.admin && !w.new_members.is_empty())
        .map(|w| (w.workspace_id.clone(), w.new_members.clone()))
        .collect()
}

pub(crate) fn waiting_for_key(listing: &Listing) -> Vec<Workspace> {
    listing
        .workspaces
        .iter()
        .filter(|w| !w.personal && w.key.is_none())
        .map(|w| Workspace {
            id: w.workspace_id.clone(),
            name: w.name.clone(),
            personal: false,
            admin: w.admin,
        })
        .collect()
}

/// Seals each Workspace Key to the Members who joined. A seal that fails is only logged, and
/// left for the next listing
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

fn refused(error: anyhow::Error, doing: &str) -> anyhow::Error {
    let known = match error.downcast_ref::<CoordinatorError>() {
        Some(CoordinatorError::WorkspacesOff(_)) => Some(WorkspaceError::WorkspacesOff),
        Some(CoordinatorError::NotAdmin(_)) => Some(WorkspaceError::NotAdmin),
        Some(CoordinatorError::WorkspaceNotFound(_)) => Some(WorkspaceError::NoSuchWorkspace),
        _ => None,
    };
    match known {
        Some(known) => error.context(known),
        None => error.context(doing.to_string()),
    }
}
