use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use slashfs_core::coordinator::{
    AgentDriveListing, AgentGrant, AgentRecord, CoordinatorClient, CoordinatorError, DriveAccess,
    NewAgent, NewGeneration,
};
use slashfs_core::crypto::agent::{AgentSecretKey, seal_drive_key};
use slashfs_core::{Drive, Head};

use crate::drives::{self, DriveDirectory, HeadDirectory, LiveConnection, NameProblem, NamedDrive};
use crate::generations::{KeyOpener, SealedKeys};
use crate::keys::MasterKeys;
use crate::network::Services;
use crate::reference::{self, Kind};
use crate::workspaces::WorkspaceError;

pub const AGENT_TOKEN_ENV: &str = "SLASHFS_AGENT_TOKEN";

const TOKEN_PREFIX: &str = "sfagent1_";

const AGENT_ACCOUNT_PREFIX: &str = "agent_";

const MAX_NAME_CHARS: usize = 64;

/// An Agent's credentials: its Clerk API key and the secret key its Drive Keys are sealed to.
/// Nothing prints it but [`expose`](Self::expose)
#[derive(Clone)]
pub struct AgentToken {
    api_key: String,
    secret_key: Arc<AgentSecretKey>,
}

impl std::fmt::Debug for AgentToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AgentToken(..)")
    }
}

impl AgentToken {
    fn new(api_key: String, secret_key: AgentSecretKey) -> Self {
        Self {
            api_key,
            secret_key: Arc::new(secret_key),
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        let bytes = text
            .strip_prefix(TOKEN_PREFIX)
            .and_then(|body| URL_SAFE_NO_PAD.decode(body).ok())
            .ok_or(AgentError::TokenInvalid)?;
        let (secret, api_key) = bytes.split_at_checked(32).ok_or(AgentError::TokenInvalid)?;
        let api_key = String::from_utf8(api_key.to_vec()).map_err(|_| AgentError::TokenInvalid)?;
        if api_key.is_empty() || api_key.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(AgentError::TokenInvalid.into());
        }
        let secret: [u8; 32] = secret.try_into().map_err(|_| AgentError::TokenInvalid)?;
        Ok(Self::new(api_key, AgentSecretKey::from_bytes(secret)))
    }

    pub fn from_env() -> Result<Option<Self>> {
        match std::env::var(AGENT_TOKEN_ENV) {
            Ok(text) => Self::parse(&text)
                .with_context(|| format!("reading {AGENT_TOKEN_ENV}"))
                .map(Some),
            Err(_) => Ok(None),
        }
    }

    #[must_use]
    pub fn expose(&self) -> String {
        let mut bytes = Vec::with_capacity(32 + self.api_key.len());
        bytes.extend_from_slice(&self.secret_key.to_bytes());
        bytes.extend_from_slice(self.api_key.as_bytes());
        format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
    }

    #[must_use]
    pub fn api_key(&self) -> &str {
        &self.api_key
    }

    #[must_use]
    pub fn public_key(&self) -> [u8; 32] {
        self.secret_key.public_key()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AgentError {
    #[error("{name:?} can't be an Agent name: {problem}")]
    InvalidName { name: String, problem: NameProblem },
    #[error("an Agent needs at least one Drive")]
    NoDrives,
    #[error("one of the chosen Drives is not one of your Drives on this Mac")]
    NotYourDrive,
    #[error("an Agent's Drives must all be in one Workspace")]
    SeveralWorkspaces,
    #[error("that is not a slashfs Agent token")]
    TokenInvalid,
    #[error("the Coordinator refused the Agent token; the Agent may have been removed")]
    TokenRefused,
    #[error("the Agent token does not open the key of one of its Drives")]
    KeyDoesNotOpen,
    #[error("this Agent's Drives are in Workspace {actual}, not {wanted}")]
    OtherWorkspace { wanted: String, actual: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDrive {
    pub drive_id: [u8; 32],
    pub name: Option<String>,
    pub access: DriveAccess,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub id: [u8; 16],
    pub workspace_id: String,
    pub name: String,
    pub drives: Vec<AgentDrive>,
    pub created_at: SystemTime,
    pub last_connected_at: Option<SystemTime>,
}

impl Agent {
    fn new(record: AgentRecord, names: &[NamedDrive]) -> Self {
        let name_of = |id: &[u8; 32]| {
            names
                .iter()
                .find(|d| d.drive.id == *id)
                .map(|d| d.name.clone())
        };
        Self {
            id: record.agent_id,
            workspace_id: record.workspace_id,
            name: record.name,
            drives: record
                .drives
                .into_iter()
                .map(|(drive_id, access)| AgentDrive {
                    drive_id,
                    name: name_of(&drive_id),
                    access,
                })
                .collect(),
            created_at: record.created_at,
            last_connected_at: record.last_connected_at,
        }
    }
}

/// A new Agent and its token, which is kept nowhere: show it to the Admin once
#[derive(Debug, Clone)]
pub struct CreatedAgent {
    pub agent: Agent,
    pub token: AgentToken,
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
        Some(problem) => Err(AgentError::InvalidName {
            name: name.to_string(),
            problem,
        }
        .into()),
        None => Ok(()),
    }
}

/// Makes an Agent for `choices`, Drives this Mac opens in one Workspace the account is an
/// Admin of. Nothing is made if a check fails
pub fn create(
    directory: &dyn DriveDirectory,
    keys: &MasterKeys,
    name: &str,
    choices: &[([u8; 32], DriveAccess)],
) -> Result<CreatedAgent> {
    check_name(name)?;
    if choices.is_empty() {
        return Err(AgentError::NoDrives.into());
    }
    let (_, mine) = drives::list_for_account(directory, keys)?;
    let chosen = choices
        .iter()
        .map(|(id, access)| {
            mine.drives
                .iter()
                .find(|d| d.drive.id == *id)
                .map(|drive| (drive, *access))
                .ok_or(AgentError::NotYourDrive)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let workspace_id = chosen[0].0.workspace_id.clone();
    if chosen.iter().any(|(d, _)| d.workspace_id != workspace_id) {
        return Err(AgentError::SeveralWorkspaces.into());
    }
    if !mine
        .workspaces
        .iter()
        .any(|w| w.id == workspace_id && w.admin)
    {
        return Err(WorkspaceError::NotAdmin.into());
    }

    let secret_key = AgentSecretKey::generate();
    let public_key = secret_key.public_key();
    let drives = chosen
        .iter()
        .map(|(drive, access)| {
            Ok(AgentGrant {
                drive_id: drive.drive.id,
                access: *access,
                generation: drive.generation,
                sealed_key: seal_drive_key(
                    &public_key,
                    &drive.drive.id,
                    drive.generation,
                    drive.drive.keys.newest(),
                    &drive.name,
                )?,
            })
        })
        .collect::<Result<Vec<_>, slashfs_core::Error>>()
        .context("sealing the Drive Keys to the Agent")?;
    let created = directory
        .create_agent(
            &workspace_id,
            &NewAgent {
                name: name.to_string(),
                public_key,
                drives,
            },
        )
        .with_context(|| format!("making Agent {name:?}"))?;
    Ok(CreatedAgent {
        agent: Agent::new(created.agent, &mine.drives),
        token: AgentToken::new(created.api_key, secret_key),
    })
}

pub fn list(directory: &dyn DriveDirectory, keys: &MasterKeys) -> Result<Vec<Agent>> {
    let (user_id, mine) = drives::list_for_account(directory, keys)?;
    let shared = mine
        .workspaces
        .iter()
        .filter(|w| !w.personal && w.admin)
        .map(|w| w.id.as_str());
    let mut agents = Vec::new();
    for workspace_id in std::iter::once(user_id.as_str()).chain(shared) {
        agents.extend(
            directory
                .agents(workspace_id)?
                .into_iter()
                .map(|record| Agent::new(record, &mine.drives)),
        );
    }
    Ok(agents)
}

/// Removes the Agent. Its API key is revoked at once, so its token stops working on its next call
pub fn remove(
    directory: &dyn DriveDirectory,
    workspace_id: &str,
    agent_id: &[u8; 16],
) -> Result<()> {
    directory.remove_agent(workspace_id, agent_id)
}

pub trait AgentDirectory: HeadDirectory {
    fn drives(&self) -> Result<AgentDriveListing>;
}

pub struct AgentConnection {
    runtime: tokio::runtime::Runtime,
    client: CoordinatorClient,
}

impl std::fmt::Debug for AgentConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentConnection")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

impl AgentConnection {
    pub fn connect(services: &Services, token: &AgentToken) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("starting the Coordinator client")?;
        Ok(Self {
            runtime,
            client: CoordinatorClient::new(&services.coordinator_url, token.api_key.clone()),
        })
    }
}

impl AgentDirectory for AgentConnection {
    fn drives(&self) -> Result<AgentDriveListing> {
        Ok(self.runtime.block_on(self.client.list_agent_drives())?)
    }
}

impl HeadDirectory for AgentConnection {
    fn head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>> {
        drives::coordinator_head(&self.runtime, &self.client, drive_id)
    }

    fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<()> {
        drives::coordinator_move_head(
            &self.runtime,
            &self.client,
            drive_id,
            expected,
            head,
            generation,
        )
    }

    fn sealed_keys(&self, drive_id: &[u8; 32]) -> Result<SealedKeys> {
        let record = self
            .runtime
            .block_on(self.client.get_agent_drive(drive_id))
            .map_err(|e| refused(e.into()))?;
        Ok(SealedKeys::from(&record))
    }

    fn add_generation(&self, _drive_id: &[u8; 32], _generation: &NewGeneration) -> Result<()> {
        anyhow::bail!("an Agent can't make a Drive Key Generation")
    }

    fn live_sync(&self, drive_id: &[u8; 32]) -> Result<Box<dyn LiveConnection>> {
        drives::coordinator_live_sync(&self.client, drive_id)
    }
}

pub fn drives(directory: &dyn AgentDirectory, token: &AgentToken) -> Result<Vec<NamedDrive>> {
    let listing = directory.drives().map_err(refused)?;
    let opener = KeyOpener::agent(Arc::clone(&token.secret_key));
    let account_id = format!("{AGENT_ACCOUNT_PREFIX}{}", crate::hex(&listing.agent_id));
    listing
        .drives
        .into_iter()
        .map(|record| {
            let opened = opener
                .open(&record.drive_id, &SealedKeys::from(&record))
                .map_err(|_| AgentError::KeyDoesNotOpen)?;
            Ok(NamedDrive {
                name: opened.name,
                drive: Drive {
                    id: record.drive_id,
                    keys: opened.keys,
                },
                head: record.head,
                workspace_id: record.workspace_id,
                generation: record.generation,
                access: record.access,
                opener: opener.clone(),
                account_id: account_id.clone(),
            })
        })
        .collect()
}

/// Opens the Agent's Drive `drive` names: its ID, a unique prefix of its ID, or its Slug. An
/// Agent's Drives are all in one Workspace, so `workspace`, if given, must be that Workspace's
/// ID; an Agent can't look Workspace Slugs up
///
/// # Errors
///
/// A [`ReferenceError`] if `drive` names none of the Agent's Drives, or more than one, and
/// [`AgentError::OtherWorkspace`] if its Drives are in another Workspace than `workspace`
pub fn open(
    directory: &dyn AgentDirectory,
    token: &AgentToken,
    workspace: Option<&str>,
    drive: &str,
) -> Result<NamedDrive> {
    reference::check(Kind::Drive, drive)?;
    let mut all = drives(directory, token)?;
    if let (Some(wanted), Some(first)) = (workspace, all.first())
        && !all.iter().any(|d| d.workspace_id == wanted)
    {
        return Err(AgentError::OtherWorkspace {
            wanted: wanted.to_string(),
            actual: first.workspace_id.clone(),
        }
        .into());
    }
    let candidates = drives::candidates(&all, |_| true);
    let i = reference::resolve(Kind::Drive, drive, &candidates)?;
    Ok(all.swap_remove(i))
}

fn refused(error: anyhow::Error) -> anyhow::Error {
    match error.downcast_ref::<CoordinatorError>() {
        Some(CoordinatorError::NotSignedIn(_)) => error.context(AgentError::TokenRefused),
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_reads_back_as_the_same_api_key_and_secret_key() {
        let token = AgentToken::new("ak_live_123".into(), AgentSecretKey::generate());

        let text = token.expose();
        let again = AgentToken::parse(&format!("  {text}\n")).unwrap();

        assert!(text.starts_with("sfagent1_"));
        assert!(
            text.chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)),
            "pastes as one shell word: {text}"
        );
        assert_eq!(again.api_key(), "ak_live_123");
        assert_eq!(again.public_key(), token.public_key());
    }

    #[test]
    fn text_that_is_not_a_token_is_refused() {
        let good = AgentToken::new("ak_1".into(), AgentSecretKey::generate()).expose();
        let short = format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode([1u8; 20]));
        let no_key = format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode([1u8; 32]));

        for text in [
            "",
            "ak_1",
            &good.replace("sfagent1_", "sfagent2_"),
            &format!("{good}!"),
            &short,
            &no_key,
        ] {
            let err = AgentToken::parse(text).unwrap_err();
            assert_eq!(
                err.downcast_ref::<AgentError>(),
                Some(&AgentError::TokenInvalid),
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_token_never_prints() {
        let token = AgentToken::new("ak_secret".into(), AgentSecretKey::generate());
        assert_eq!(format!("{token:?}"), "AgentToken(..)");
    }

    #[test]
    fn agent_names_follow_the_coordinators_rules() {
        assert!(check_name("CI sandbox").is_ok());
        assert!(
            check_name("bot/1").is_ok(),
            "a slash is fine: it names no folder"
        );
        for (name, problem) in [
            ("", NameProblem::Empty),
            (&"x".repeat(65), NameProblem::TooLong),
            (" x", NameProblem::EdgeSpace),
            ("a\tb", NameProblem::ControlCharacter),
        ] {
            let err = check_name(name).unwrap_err();
            assert_eq!(
                err.downcast_ref::<AgentError>(),
                Some(&AgentError::InvalidName {
                    name: name.to_string(),
                    problem
                })
            );
        }
    }
}
