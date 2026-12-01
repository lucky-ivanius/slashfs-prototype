mod agents;
mod live;
mod workspaces;

use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use agents::{
    AgentDriveListing, AgentDriveRecord, AgentGrant, AgentRecord, CreatedAgent, DriveAccess,
    NewAgent,
};
pub use live::LiveSync;
pub use workspaces::Invitation;

use crate::engine::Head;
use crate::manifest::Location;
use crate::storage::TxSeq;

const COMMIT_TIMEOUT: Duration = Duration::from_secs(120);

const DRIVE_TIMEOUT: Duration = Duration::from_secs(30);

/// One subtree root of a Pack's 0G Merkle tree, covering 2^`height` 256-byte sectors
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionNode {
    pub root: [u8; 32],
    pub height: u32,
}

impl From<&slashfs_zg::SubmissionNode> for SubmissionNode {
    fn from(node: &slashfs_zg::SubmissionNode) -> Self {
        Self {
            root: node.root,
            height: node.height,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackSubmission {
    pub length: u64,
    pub nodes: Vec<SubmissionNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitReceipt {
    pub tx_hash: String,
    pub tx_seqs: Vec<TxSeq>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveRecord {
    pub workspace_id: String,
    pub drive_id: [u8; 32],
    pub generation: u32,
    pub workspace_generation: u32,
    pub wrapped_key: Vec<u8>,
    pub previous_keys: Vec<Vec<u8>>,
    pub needs_generation: bool,
    pub agents: Vec<DriveAgent>,
    pub head: Option<Head>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriveAgent {
    pub agent_id: [u8; 16],
    pub public_key: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGeneration {
    pub generation: u32,
    pub workspace_generation: u32,
    pub wrapped_key: Vec<u8>,
    pub previous_key: Vec<u8>,
    pub agents: Vec<SealedForAgent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedForAgent {
    pub agent_id: [u8; 16],
    pub sealed_key: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDrive {
    pub workspace_id: String,
    pub drive_id: [u8; 32],
    pub generation: u32,
    pub wrapped_key: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveListing {
    pub user_id: String,
    pub drives: Vec<DriveRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRecord {
    pub workspace_id: String,
    pub personal: bool,
    pub name: Option<String>,
    pub admin: bool,
    pub generation: u32,
    /// The Workspace Key as this account opens it. `None` in a shared Workspace until an Admin
    /// seals the current generation to the account
    pub key: Option<Vec<u8>>,
    pub previous_keys: Vec<Vec<u8>>,
    pub needs_generation: bool,
    pub members: Vec<WorkspaceMember>,
    pub new_members: Vec<WorkspaceMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMember {
    pub user_id: String,
    pub public_key: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkspaceGeneration {
    pub generation: u32,
    pub previous_key: Vec<u8>,
    pub members: Vec<SealedForMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedForMember {
    pub user_id: String,
    pub sealed_key: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceListing {
    pub user_id: String,
    pub workspaces: Vec<WorkspaceRecord>,
    pub can_create_workspaces: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRecord {
    pub user_id: String,
    pub public_key: Option<[u8; 32]>,
    pub devices: u32,
    pub recovery_key_copied: bool,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CoordinatorError {
    #[error("the Coordinator did not accept your sign-in: {0}")]
    NotSignedIn(String),

    /// The user reaches no Drive with this ID. A Drive another account owns looks the same
    #[error("{0}")]
    DriveNotFound(String),

    #[error("{0}")]
    DriveExists(String),

    #[error("{0}")]
    WorkspaceExists(String),

    #[error("{0}")]
    AccountKeyExists(String),

    #[error("the Drive's Head moved since this Commit started")]
    HeadMoved { current: Option<Head> },

    #[error("the Coordinator refused the call (HTTP {status}): {message}")]
    Refused { status: u16, message: String },

    #[error("could not reach the Coordinator at {url}")]
    Unreachable {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    #[error("the Coordinator sent an answer slashfs cannot read: {0}")]
    BadResponse(String),

    #[error("{0}")]
    ReadOnly(String),

    #[error("{0}")]
    OldGeneration(String),

    #[error("{0}")]
    AgentsChanged(String),

    #[error("{0}")]
    MembersChanged(String),

    #[error("{0}")]
    AgentNotFound(String),

    /// The user is no Member of this Workspace, or it isn't set up. Another account's Workspace
    /// looks the same
    #[error("{0}")]
    WorkspaceNotFound(String),

    #[error("{0}")]
    NotAdmin(String),

    #[error("{0}")]
    WorkspacesOff(String),

    #[error("{0}")]
    MemberNotFound(String),

    #[error("the Live Sync connection to the Coordinator failed: {0}")]
    LiveSync(String),
}

/// Gives a [`CoordinatorClient`] the sign-in token before each call. It runs on a blocking
/// thread, so it may read the Keychain or refresh the token over the network
pub trait AccessToken: Send + Sync {
    fn access_token(&self) -> Result<String, String>;
}

struct FixedToken(String);

impl AccessToken for FixedToken {
    fn access_token(&self) -> Result<String, String> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
pub struct CoordinatorClient {
    http: reqwest::Client,
    base_url: String,
    token: Arc<dyn AccessToken>,
}

impl std::fmt::Debug for CoordinatorClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoordinatorClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl CoordinatorClient {
    /// A client with a fixed `access_token`, for brief use. A long-lived client should use
    /// [`with_token`](Self::with_token) so the token can be refreshed
    #[must_use]
    pub fn new(base_url: &str, access_token: String) -> Self {
        Self::with_token(base_url, Arc::new(FixedToken(access_token)))
    }

    #[must_use]
    pub fn with_token(base_url: &str, token: Arc<dyn AccessToken>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
        }
    }

    /// Asks the Coordinator to submit one Commit's Packs to 0G in a single transaction that it
    /// pays for
    pub async fn submit_commit(
        &self,
        drive_id: &[u8; 32],
        packs: &[PackSubmission],
    ) -> Result<CommitReceipt, CoordinatorError> {
        let body = CommitRequest {
            drive_id: hex_bytes(drive_id),
            packs: packs
                .iter()
                .map(|pack| PackBody {
                    length: pack.length,
                    nodes: pack
                        .nodes
                        .iter()
                        .map(|node| NodeBody {
                            root: hex_bytes(&node.root),
                            height: node.height,
                        })
                        .collect(),
                })
                .collect(),
        };
        let landed: CommitResponse = self
            .call(Method::POST, "/v1/commits", Some(&body), COMMIT_TIMEOUT)
            .await?;
        Ok(CommitReceipt {
            tx_hash: landed.tx_hash,
            tx_seqs: landed.tx_seqs.into_iter().map(TxSeq).collect(),
        })
    }

    pub async fn list_drives(&self) -> Result<DriveListing, CoordinatorError> {
        let listed: DriveList = self
            .call(Method::GET, "/v1/drives", None::<&()>, DRIVE_TIMEOUT)
            .await?;
        Ok(DriveListing {
            user_id: listed.user_id,
            drives: listed
                .drives
                .into_iter()
                .map(DriveBody::parse)
                .collect::<Result<_, _>>()?,
        })
    }

    pub async fn create_drive(&self, drive: &NewDrive) -> Result<DriveRecord, CoordinatorError> {
        let body = NewDriveBody {
            workspace_id: &drive.workspace_id,
            drive_id: hex_bytes(&drive.drive_id),
            generation: drive.generation,
            wrapped_key: hex_bytes(&drive.wrapped_key),
        };
        let created: DriveBody = self
            .call(Method::POST, "/v1/drives", Some(&body), DRIVE_TIMEOUT)
            .await?;
        created.parse()
    }

    pub async fn list_workspaces(&self) -> Result<WorkspaceListing, CoordinatorError> {
        let listed: WorkspaceList = self
            .call(Method::GET, "/v1/workspaces", None::<&()>, DRIVE_TIMEOUT)
            .await?;
        Ok(WorkspaceListing {
            user_id: listed.user_id,
            can_create_workspaces: listed.can_create_workspaces,
            workspaces: listed
                .workspaces
                .into_iter()
                .map(WorkspaceBody::parse)
                .collect::<Result<_, _>>()?,
        })
    }

    /// Sets up the user's personal Workspace with its Workspace Key wrapped under their Master
    /// Key. The same key again changes nothing
    pub async fn create_personal_workspace(
        &self,
        wrapped_key: &[u8],
    ) -> Result<WorkspaceRecord, CoordinatorError> {
        let body = NewWorkspace {
            wrapped_key: hex_bytes(wrapped_key),
        };
        let created: WorkspaceBody = self
            .call(
                Method::PUT,
                "/v1/workspaces/personal",
                Some(&body),
                DRIVE_TIMEOUT,
            )
            .await?;
        created.parse()
    }

    /// Stores the account's X25519 public key. The same key again changes nothing; another key
    /// fails with [`CoordinatorError::AccountKeyExists`]
    pub async fn set_account_key(&self, public_key: &[u8; 32]) -> Result<(), CoordinatorError> {
        let body = AccountKey {
            public_key: hex_bytes(public_key),
        };
        let _: AccountBody = self
            .call(Method::PUT, "/v1/account/key", Some(&body), DRIVE_TIMEOUT)
            .await?;
        Ok(())
    }

    pub async fn get_account(&self) -> Result<AccountRecord, CoordinatorError> {
        let account: AccountBody = self
            .call(Method::GET, "/v1/account", None::<&()>, DRIVE_TIMEOUT)
            .await?;
        account.parse()
    }

    /// Records that the device with random ID `device_id` opened one of the account's Drives.
    /// Recording it again changes nothing
    pub async fn record_device(
        &self,
        device_id: &[u8; 16],
    ) -> Result<AccountRecord, CoordinatorError> {
        let path = format!("/v1/account/devices/{}", hex_bytes(device_id));
        let account: AccountBody = self
            .call(Method::PUT, &path, None::<&()>, DRIVE_TIMEOUT)
            .await?;
        account.parse()
    }

    pub async fn mark_recovery_key_copied(&self) -> Result<AccountRecord, CoordinatorError> {
        let account: AccountBody = self
            .call(
                Method::PUT,
                "/v1/account/recovery-key-copied",
                None::<&()>,
                DRIVE_TIMEOUT,
            )
            .await?;
        account.parse()
    }

    pub async fn get_drive(&self, drive_id: &[u8; 32]) -> Result<DriveRecord, CoordinatorError> {
        let path = format!("/v1/drives/{}", hex_bytes(drive_id));
        let drive: DriveBody = self
            .call(Method::GET, &path, None::<&()>, DRIVE_TIMEOUT)
            .await?;
        drive.parse()
    }

    /// Moves the Drive's Head to `head` only if it is still `expected`, by compare-and-swap.
    /// Otherwise fails with [`CoordinatorError::HeadMoved`], which carries the current Head
    pub async fn move_head(
        &self,
        drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
        generation: u32,
    ) -> Result<(), CoordinatorError> {
        let body = MoveHead {
            expected: expected.map(HeadBody::from),
            head: HeadBody::from(head),
            generation,
        };
        let path = format!("/v1/drives/{}/head", hex_bytes(drive_id));
        let _: MovedHead = self
            .call(Method::PUT, &path, Some(&body), DRIVE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Stores the Drive's next Drive Key Generation if the Drive is still at the one before it.
    /// Fails if another app made it first or the Drive's Agents changed since it was read
    pub async fn add_generation(
        &self,
        drive_id: &[u8; 32],
        generation: &NewGeneration,
    ) -> Result<DriveRecord, CoordinatorError> {
        let body = NewGenerationBody {
            generation: generation.generation,
            workspace_generation: generation.workspace_generation,
            wrapped_key: hex_bytes(&generation.wrapped_key),
            previous_key: hex_bytes(&generation.previous_key),
            agents: generation
                .agents
                .iter()
                .map(|a| SealedForAgentBody {
                    agent_id: hex_bytes(&a.agent_id),
                    sealed_key: hex_bytes(&a.sealed_key),
                })
                .collect(),
        };
        let path = format!("/v1/drives/{}/generations", hex_bytes(drive_id));
        let drive: DriveBody = self
            .call(Method::POST, &path, Some(&body), DRIVE_TIMEOUT)
            .await?;
        drive.parse()
    }

    async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
        timeout: Duration,
    ) -> Result<T, CoordinatorError> {
        let text = self.send(method, path, body, timeout).await?;
        serde_json::from_str(&text).map_err(|e| CoordinatorError::BadResponse(e.to_string()))
    }

    async fn send<B: Serialize>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
        timeout: Duration,
    ) -> Result<String, CoordinatorError> {
        let url = format!("{}{path}", self.base_url);
        let unreachable = |source| CoordinatorError::Unreachable {
            url: url.clone(),
            source,
        };
        let access_token = self.access_token().await?;
        let mut request = self
            .http
            .request(method, &url)
            .bearer_auth(access_token)
            .timeout(timeout);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(unreachable)?;
        let status = response.status();
        let text = response.text().await.map_err(unreachable)?;
        if status.is_success() {
            return Ok(text);
        }
        Err(refusal(status, &text))
    }

    async fn access_token(&self) -> Result<String, CoordinatorError> {
        let token = Arc::clone(&self.token);
        tokio::task::spawn_blocking(move || token.access_token())
            .await
            .map_err(|_| {
                CoordinatorError::NotSignedIn("reading the sign-in session failed".into())
            })?
            .map_err(CoordinatorError::NotSignedIn)
    }
}

fn refusal(status: reqwest::StatusCode, text: &str) -> CoordinatorError {
    let refusal = serde_json::from_str::<ErrorResponse>(text).unwrap_or(ErrorResponse {
        error: String::new(),
        message: status.to_string(),
        head: None,
    });
    match refusal.error.as_str() {
        "not_signed_in" => CoordinatorError::NotSignedIn(refusal.message),
        "drive_not_found" => CoordinatorError::DriveNotFound(refusal.message),
        "drive_exists" => CoordinatorError::DriveExists(refusal.message),
        "workspace_exists" => CoordinatorError::WorkspaceExists(refusal.message),
        "account_key_exists" => CoordinatorError::AccountKeyExists(refusal.message),
        "read_only" => CoordinatorError::ReadOnly(refusal.message),
        "old_generation" => CoordinatorError::OldGeneration(refusal.message),
        "agents_changed" => CoordinatorError::AgentsChanged(refusal.message),
        "members_changed" => CoordinatorError::MembersChanged(refusal.message),
        "agent_not_found" => CoordinatorError::AgentNotFound(refusal.message),
        "workspace_not_found" => CoordinatorError::WorkspaceNotFound(refusal.message),
        "not_admin" => CoordinatorError::NotAdmin(refusal.message),
        "workspaces_off" => CoordinatorError::WorkspacesOff(refusal.message),
        "member_not_found" => CoordinatorError::MemberNotFound(refusal.message),
        "head_moved" => CoordinatorError::HeadMoved {
            current: refusal.head.map(Head::from),
        },
        _ => CoordinatorError::Refused {
            status: status.as_u16(),
            message: refusal.message,
        },
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CommitRequest {
    drive_id: String,
    packs: Vec<PackBody>,
}

#[derive(Serialize)]
struct PackBody {
    length: u64,
    nodes: Vec<NodeBody>,
}

#[derive(Serialize)]
struct NodeBody {
    root: String,
    height: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitResponse {
    tx_hash: String,
    tx_seqs: Vec<u64>,
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: String,
    message: String,
    #[serde(default)]
    head: Option<HeadBody>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NewDriveBody<'a> {
    workspace_id: &'a str,
    drive_id: String,
    generation: u32,
    wrapped_key: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NewWorkspace {
    wrapped_key: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountKey {
    public_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountBody {
    user_id: String,
    public_key: Option<String>,
    #[serde(default)]
    devices: u32,
    #[serde(default)]
    recovery_key_copied: bool,
}

impl AccountBody {
    fn parse(self) -> Result<AccountRecord, CoordinatorError> {
        let public_key = match self.public_key {
            None => None,
            Some(key) => Some(from_hex(&key)?.try_into().map_err(|_| {
                CoordinatorError::BadResponse(format!("{key} is not a public key"))
            })?),
        };
        Ok(AccountRecord {
            user_id: self.user_id,
            public_key,
            devices: self.devices,
            recovery_key_copied: self.recovery_key_copied,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceList {
    user_id: String,
    workspaces: Vec<WorkspaceBody>,
    #[serde(default)]
    can_create_workspaces: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceBody {
    workspace_id: String,
    personal: bool,
    #[serde(default)]
    name: Option<String>,
    #[serde(default = "default_admin")]
    admin: bool,
    generation: u32,
    #[serde(default)]
    wrapped_key: Option<String>,
    #[serde(default)]
    sealed_key: Option<String>,
    #[serde(default)]
    previous_keys: Vec<String>,
    #[serde(default)]
    needs_generation: bool,
    #[serde(default)]
    members: Vec<MemberBody>,
    #[serde(default)]
    new_members: Vec<MemberBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemberBody {
    user_id: String,
    public_key: String,
}

fn default_admin() -> bool {
    true
}

fn first_generation() -> u32 {
    1
}

impl WorkspaceBody {
    fn parse(self) -> Result<WorkspaceRecord, CoordinatorError> {
        let key = if self.personal {
            let wrapped = self.wrapped_key.as_deref().ok_or_else(|| {
                CoordinatorError::BadResponse("a personal Workspace came with no key".into())
            })?;
            Some(from_hex(wrapped)?)
        } else {
            self.sealed_key.as_deref().map(from_hex).transpose()?
        };
        Ok(WorkspaceRecord {
            workspace_id: self.workspace_id,
            personal: self.personal,
            name: self.name,
            admin: self.admin,
            generation: self.generation,
            key,
            previous_keys: parse_previous_keys(&self.previous_keys)?,
            needs_generation: self.needs_generation,
            members: parse_members(self.members)?,
            new_members: parse_members(self.new_members)?,
        })
    }
}

fn parse_members(members: Vec<MemberBody>) -> Result<Vec<WorkspaceMember>, CoordinatorError> {
    members
        .into_iter()
        .map(|m| {
            Ok(WorkspaceMember {
                public_key: fixed(&m.public_key, "a public key")?,
                user_id: m.user_id,
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveList {
    user_id: String,
    drives: Vec<DriveBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveBody {
    workspace_id: String,
    drive_id: String,
    generation: u32,
    #[serde(default = "first_generation")]
    workspace_generation: u32,
    wrapped_key: String,
    #[serde(default)]
    previous_keys: Vec<String>,
    #[serde(default)]
    needs_generation: bool,
    #[serde(default)]
    agents: Vec<DriveAgentBody>,
    head: Option<HeadBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveAgentBody {
    agent_id: String,
    public_key: String,
}

impl DriveBody {
    fn parse(self) -> Result<DriveRecord, CoordinatorError> {
        let drive_id = from_hex(&self.drive_id)?.try_into().map_err(|_| {
            CoordinatorError::BadResponse(format!("{} is not a Drive ID", self.drive_id))
        })?;
        Ok(DriveRecord {
            workspace_id: self.workspace_id,
            drive_id,
            generation: self.generation,
            workspace_generation: self.workspace_generation,
            wrapped_key: from_hex(&self.wrapped_key)?,
            previous_keys: parse_previous_keys(&self.previous_keys)?,
            needs_generation: self.needs_generation,
            agents: self
                .agents
                .iter()
                .map(|a| {
                    Ok(DriveAgent {
                        agent_id: fixed(&a.agent_id, "an Agent ID")?,
                        public_key: fixed(&a.public_key, "a public key")?,
                    })
                })
                .collect::<Result<_, CoordinatorError>>()?,
            head: self.head.map(Head::from),
        })
    }
}

fn parse_previous_keys(keys: &[String]) -> Result<Vec<Vec<u8>>, CoordinatorError> {
    keys.iter().map(|k| from_hex(k)).collect()
}

fn fixed<const N: usize>(text: &str, what: &str) -> Result<[u8; N], CoordinatorError> {
    from_hex(text)?
        .try_into()
        .map_err(|_| CoordinatorError::BadResponse(format!("{text} is not {what}")))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NewGenerationBody {
    generation: u32,
    workspace_generation: u32,
    wrapped_key: String,
    previous_key: String,
    agents: Vec<SealedForAgentBody>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SealedForAgentBody {
    agent_id: String,
    sealed_key: String,
}

#[derive(Serialize)]
struct MoveHead {
    expected: Option<HeadBody>,
    head: HeadBody,
    generation: u32,
}

#[derive(Deserialize)]
struct MovedHead {
    #[allow(dead_code, reason = "the answer is read only to check its shape")]
    head: HeadBody,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadBody {
    tx_seq: u64,
    offset: u64,
    length: u64,
}

impl From<Head> for HeadBody {
    fn from(head: Head) -> Self {
        Self {
            tx_seq: head.root.tx_seq.0,
            offset: head.root.offset,
            length: head.root.length,
        }
    }
}

impl From<HeadBody> for Head {
    fn from(body: HeadBody) -> Self {
        Self {
            root: Location {
                tx_seq: TxSeq(body.tx_seq),
                offset: body.offset,
                length: body.length,
            },
        }
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn from_hex(text: &str) -> Result<Vec<u8>, CoordinatorError> {
    text.strip_prefix("0x")
        .and_then(|digits| hex::decode(digits).ok())
        .ok_or_else(|| CoordinatorError::BadResponse(format!("{text} is not 0x-prefixed hex")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Matcher;
    use serde_json::json;

    const TOKEN: &str = "test-access-token";

    fn drive() -> [u8; 32] {
        let mut id = [0u8; 32];
        id[0] = 0xab;
        id[31] = 0x01;
        id
    }

    fn packs() -> Vec<PackSubmission> {
        vec![
            PackSubmission {
                length: 1_048_576,
                nodes: vec![SubmissionNode {
                    root: [0x11; 32],
                    height: 12,
                }],
            },
            PackSubmission {
                length: 700,
                nodes: vec![
                    SubmissionNode {
                        root: [0x22; 32],
                        height: 1,
                    },
                    SubmissionNode {
                        root: [0x33; 32],
                        height: 0,
                    },
                ],
            },
        ]
    }

    #[tokio::test]
    async fn sends_the_drive_id_and_each_packs_length_and_nodes_and_returns_the_sequence_numbers() {
        let mut coordinator = mockito::Server::new_async().await;
        let expected_body = json!({
            "driveId": format!("0xab{}01", "00".repeat(30)),
            "packs": [
                { "length": 1_048_576, "nodes": [{ "root": format!("0x{}", "11".repeat(32)), "height": 12 }] },
                { "length": 700, "nodes": [
                    { "root": format!("0x{}", "22".repeat(32)), "height": 1 },
                    { "root": format!("0x{}", "33".repeat(32)), "height": 0 },
                ] },
            ],
        });
        let call = coordinator
            .mock("POST", "/v1/commits")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(expected_body))
            .with_body(
                json!({ "txHash": "0xfeed", "txSeqs": [41, 42], "usedBytes": 1 }).to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let receipt = client.submit_commit(&drive(), &packs()).await.unwrap();

        call.assert_async().await;
        assert_eq!(
            receipt,
            CommitReceipt {
                tx_hash: "0xfeed".to_string(),
                tx_seqs: vec![TxSeq(41), TxSeq(42)],
            }
        );
    }

    #[tokio::test]
    async fn a_refused_sign_in_says_to_log_in_again() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("POST", "/v1/commits")
            .with_status(401)
            .with_body(
                json!({ "error": "not_signed_in", "message": "the sign-in token has expired; run `slashfs login`" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client.submit_commit(&drive(), &packs()).await.unwrap_err();

        assert!(matches!(err, CoordinatorError::NotSignedIn(_)), "{err:?}");
        assert!(err.to_string().contains("slashfs login"), "{err}");
    }

    #[derive(Default)]
    struct Rotating(std::sync::atomic::AtomicUsize);

    impl AccessToken for Rotating {
        fn access_token(&self) -> Result<String, String> {
            let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            Ok(format!("token-{n}"))
        }
    }

    #[tokio::test]
    async fn each_call_carries_the_token_its_source_gives_at_that_moment() {
        let mut coordinator = mockito::Server::new_async().await;
        let mut listed = |token: &str| {
            coordinator
                .mock("GET", "/v1/drives")
                .match_header("authorization", format!("Bearer {token}").as_str())
                .with_body(json!({ "userId": "user_1", "drives": [] }).to_string())
                .expect(1)
        };
        let first = listed("token-1").create_async().await;
        let second = listed("token-2").create_async().await;

        let client =
            CoordinatorClient::with_token(&coordinator.url(), Arc::new(Rotating::default()));
        client.list_drives().await.unwrap();
        client.list_drives().await.unwrap();

        first.assert_async().await;
        second.assert_async().await;
    }

    #[tokio::test]
    async fn a_token_source_that_has_no_token_stops_the_call_with_its_message() {
        struct SignedOut;
        impl AccessToken for SignedOut {
            fn access_token(&self) -> Result<String, String> {
                Err("you are not signed in; run `slashfs login`".to_string())
            }
        }

        let client = CoordinatorClient::with_token("http://127.0.0.1:9", Arc::new(SignedOut));
        let err = client.list_drives().await.unwrap_err();

        assert!(matches!(err, CoordinatorError::NotSignedIn(_)), "{err:?}");
        assert!(err.to_string().contains("slashfs login"), "{err}");
    }

    fn head(tx_seq: u64) -> Head {
        Head {
            root: Location {
                tx_seq: TxSeq(tx_seq),
                offset: 4096,
                length: 120,
            },
        }
    }

    fn new_drive(wrapped_key: &[u8]) -> NewDrive {
        NewDrive {
            workspace_id: "user_alice".to_string(),
            drive_id: drive(),
            generation: 1,
            wrapped_key: wrapped_key.to_vec(),
        }
    }

    #[tokio::test]
    async fn creating_a_drive_sends_its_workspace_id_generation_and_wrapped_key() {
        let mut coordinator = mockito::Server::new_async().await;
        let drive_id = format!("0xab{}01", "00".repeat(30));
        let sent = json!({
            "workspaceId": "user_alice",
            "driveId": drive_id,
            "generation": 1,
            "wrappedKey": "0x0102ff",
        });
        let call = coordinator
            .mock("POST", "/v1/drives")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(sent))
            .with_status(201)
            .with_body(
                json!({ "workspaceId": "user_alice", "driveId": drive_id, "generation": 1,
                        "wrappedKey": "0x0102ff", "head": null })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        client.create_drive(&new_drive(&[1, 2, 255])).await.unwrap();

        call.assert_async().await;
    }

    #[tokio::test]
    async fn a_taken_drive_id_is_its_own_error() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("POST", "/v1/drives")
            .with_status(409)
            .with_body(
                json!({ "error": "drive_exists", "message": "a Drive with ID 0xab exists" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client.create_drive(&new_drive(&[1])).await.unwrap_err();

        assert!(matches!(err, CoordinatorError::DriveExists(_)), "{err:?}");
    }

    #[tokio::test]
    async fn listing_drives_reads_each_workspace_generation_wrapped_key_and_head() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("GET", "/v1/drives")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .with_body(
                json!({ "userId": "user_alice", "drives": [
                    { "workspaceId": "user_alice", "driveId": format!("0xab{}01", "00".repeat(30)),
                      "generation": 1, "wrappedKey": "0xaabb", "head": null },
                    { "workspaceId": "org_team", "driveId": format!("0x{}", "cd".repeat(32)),
                      "generation": 3, "workspaceGeneration": 2, "wrappedKey": "0x01",
                      "previousKeys": ["0x02", "0x0304"], "needsGeneration": true,
                      "agents": [{ "agentId": format!("0x{}", "11".repeat(16)),
                                   "publicKey": format!("0x{}", "22".repeat(32)) }],
                      "head": { "txSeq": 42, "offset": 4096, "length": 120 } },
                ] })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let listed = client.list_drives().await.unwrap();

        assert_eq!(listed.user_id, "user_alice");
        assert_eq!(
            listed.drives,
            vec![
                DriveRecord {
                    workspace_id: "user_alice".to_string(),
                    drive_id: drive(),
                    generation: 1,
                    workspace_generation: 1,
                    wrapped_key: vec![0xaa, 0xbb],
                    previous_keys: Vec::new(),
                    needs_generation: false,
                    agents: Vec::new(),
                    head: None,
                },
                DriveRecord {
                    workspace_id: "org_team".to_string(),
                    drive_id: [0xcd; 32],
                    generation: 3,
                    workspace_generation: 2,
                    wrapped_key: vec![1],
                    previous_keys: vec![vec![2], vec![3, 4]],
                    needs_generation: true,
                    agents: vec![DriveAgent {
                        agent_id: [0x11; 16],
                        public_key: [0x22; 32],
                    }],
                    head: Some(head(42)),
                },
            ]
        );
    }

    #[tokio::test]
    async fn listing_workspaces_from_a_coordinator_before_shared_ones_reads_the_personal_one() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("GET", "/v1/workspaces")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .with_body(
                json!({ "userId": "user_alice", "workspaces": [
                    { "workspaceId": "user_alice", "personal": true, "generation": 1,
                      "wrappedKey": "0xaabb" },
                ] })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let listed = client.list_workspaces().await.unwrap();

        assert_eq!(listed.user_id, "user_alice");
        assert_eq!(
            listed.workspaces,
            vec![WorkspaceRecord {
                workspace_id: "user_alice".to_string(),
                personal: true,
                name: None,
                admin: true,
                generation: 1,
                key: Some(vec![0xaa, 0xbb]),
                previous_keys: Vec::new(),
                needs_generation: false,
                members: Vec::new(),
                new_members: Vec::new(),
            }]
        );
        assert!(!listed.can_create_workspaces);
    }

    #[tokio::test]
    async fn setting_up_the_personal_workspace_sends_its_wrapped_key() {
        let mut coordinator = mockito::Server::new_async().await;
        let call = coordinator
            .mock("PUT", "/v1/workspaces/personal")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(json!({ "wrappedKey": "0x0102ff" })))
            .with_status(201)
            .with_body(
                json!({ "workspaceId": "user_alice", "personal": true, "generation": 1,
                        "wrappedKey": "0x0102ff" })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let made = client
            .create_personal_workspace(&[1, 2, 255])
            .await
            .unwrap();

        call.assert_async().await;
        assert_eq!(made.generation, 1);
    }

    #[tokio::test]
    async fn a_personal_workspace_set_up_with_another_key_is_its_own_error() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("PUT", "/v1/workspaces/personal")
            .with_status(409)
            .with_body(
                json!({ "error": "workspace_exists", "message": "set up with another key" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client.create_personal_workspace(&[1]).await.unwrap_err();

        assert!(
            matches!(err, CoordinatorError::WorkspaceExists(_)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn setting_the_account_key_sends_the_public_key() {
        let mut coordinator = mockito::Server::new_async().await;
        let public_key = format!("0x{}", "5a".repeat(32));
        let call = coordinator
            .mock("PUT", "/v1/account/key")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(json!({ "publicKey": public_key })))
            .with_body(json!({ "userId": "user_alice", "publicKey": public_key }).to_string())
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        client.set_account_key(&[0x5a; 32]).await.unwrap();

        call.assert_async().await;
    }

    #[tokio::test]
    async fn the_account_reads_back_with_its_devices_and_whether_the_recovery_key_was_copied() {
        let mut coordinator = mockito::Server::new_async().await;
        let public_key = format!("0x{}", "5a".repeat(32));
        coordinator
            .mock("GET", "/v1/account")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .with_body(
                json!({
                    "userId": "user_alice",
                    "publicKey": public_key,
                    "devices": 2,
                    "recoveryKeyCopied": true,
                })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let account = client.get_account().await.unwrap();

        assert_eq!(
            account,
            AccountRecord {
                user_id: "user_alice".to_string(),
                public_key: Some([0x5a; 32]),
                devices: 2,
                recovery_key_copied: true,
            }
        );
    }

    #[tokio::test]
    async fn recording_a_device_puts_its_id_in_the_path() {
        let mut coordinator = mockito::Server::new_async().await;
        let call = coordinator
            .mock(
                "PUT",
                format!("/v1/account/devices/0x{}", "0f".repeat(16)).as_str(),
            )
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .with_body(
                json!({
                    "userId": "user_alice",
                    "publicKey": null,
                    "devices": 1,
                    "recoveryKeyCopied": false,
                })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let account = client.record_device(&[0x0f; 16]).await.unwrap();

        call.assert_async().await;
        assert_eq!(account.devices, 1);
        assert_eq!(account.public_key, None);
    }

    #[tokio::test]
    async fn marking_the_recovery_key_copied_answers_with_the_account() {
        let mut coordinator = mockito::Server::new_async().await;
        let call = coordinator
            .mock("PUT", "/v1/account/recovery-key-copied")
            .with_body(
                json!({
                    "userId": "user_alice",
                    "publicKey": null,
                    "devices": 1,
                    "recoveryKeyCopied": true,
                })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let account = client.mark_recovery_key_copied().await.unwrap();

        call.assert_async().await;
        assert!(account.recovery_key_copied);
    }

    #[tokio::test]
    async fn an_account_set_up_with_another_key_is_its_own_error() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("PUT", "/v1/account/key")
            .with_status(409)
            .with_body(
                json!({ "error": "account_key_exists", "message": "another Master Key" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client.set_account_key(&[1; 32]).await.unwrap_err();

        assert!(
            matches!(err, CoordinatorError::AccountKeyExists(_)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_listed_drive_with_a_malformed_id_is_a_bad_response() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("GET", "/v1/drives")
            .with_body(
                json!({ "userId": "user_alice", "drives": [{ "workspaceId": "user_alice",
                    "driveId": "0x1234", "generation": 1, "wrappedKey": "0x01", "head": null }] })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client.list_drives().await.unwrap_err();

        assert!(matches!(err, CoordinatorError::BadResponse(_)), "{err:?}");
    }

    #[tokio::test]
    async fn moving_the_head_names_the_head_it_expects_the_new_one_and_its_generation() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/head", "00".repeat(30));
        let call = coordinator
            .mock("PUT", path.as_str())
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(json!({
                "expected": null,
                "head": { "txSeq": 42, "offset": 4096, "length": 120 },
                "generation": 2,
            })))
            .with_body(
                json!({ "head": { "txSeq": 42, "offset": 4096, "length": 120 } }).to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        client.move_head(&drive(), None, head(42), 2).await.unwrap();

        call.assert_async().await;
    }

    #[tokio::test]
    async fn getting_a_drive_reads_its_head_now() {
        let mut coordinator = mockito::Server::new_async().await;
        let id = format!("0xab{}01", "00".repeat(30));
        let call = coordinator
            .mock("GET", format!("/v1/drives/{id}").as_str())
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .with_body(
                json!({ "workspaceId": "user_alice", "driveId": id, "generation": 1,
                    "wrappedKey": "0x01", "head": { "txSeq": 42, "offset": 4096, "length": 120 } })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let drive = client.get_drive(&drive()).await.unwrap();

        call.assert_async().await;
        assert_eq!(drive.head, Some(head(42)));
    }

    #[tokio::test]
    async fn a_head_that_moved_on_comes_back_with_the_current_head() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/head", "00".repeat(30));
        coordinator
            .mock("PUT", path.as_str())
            .match_body(Matcher::PartialJson(json!({
                "expected": { "txSeq": 41, "offset": 4096, "length": 120 },
            })))
            .with_status(409)
            .with_body(
                json!({
                    "error": "head_moved",
                    "message": "the Drive's Head moved since this Commit started; nothing was changed",
                    "head": { "txSeq": 43, "offset": 4096, "length": 120 },
                })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client
            .move_head(&drive(), Some(head(41)), head(42), 1)
            .await
            .unwrap_err();

        assert!(
            matches!(err, CoordinatorError::HeadMoved { current: Some(h) } if h == head(43)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_head_move_sealed_with_an_old_generation_is_its_own_error() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/head", "00".repeat(30));
        coordinator
            .mock("PUT", path.as_str())
            .with_status(409)
            .with_body(
                json!({ "error": "old_generation", "message": "the Drive has a newer generation" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client
            .move_head(&drive(), None, head(1), 1)
            .await
            .unwrap_err();

        assert!(matches!(err, CoordinatorError::OldGeneration(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_new_generation_sends_its_wrapped_key_previous_key_and_each_agents_sealed_key() {
        let mut coordinator = mockito::Server::new_async().await;
        let id = format!("0xab{}01", "00".repeat(30));
        let call = coordinator
            .mock("POST", format!("/v1/drives/{id}/generations").as_str())
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(json!({
                "generation": 2, "workspaceGeneration": 3, "wrappedKey": "0x0102",
                "previousKey": "0x03",
                "agents": [{ "agentId": format!("0x{}", "11".repeat(16)), "sealedKey": "0x04" }],
            })))
            .with_body(
                json!({ "workspaceId": "user_alice", "driveId": id, "generation": 2,
                    "wrappedKey": "0x0102", "previousKeys": ["0x03"], "needsGeneration": false,
                    "head": null })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let drive = client
            .add_generation(
                &drive(),
                &NewGeneration {
                    generation: 2,
                    workspace_generation: 3,
                    wrapped_key: vec![1, 2],
                    previous_key: vec![3],
                    agents: vec![SealedForAgent {
                        agent_id: [0x11; 16],
                        sealed_key: vec![4],
                    }],
                },
            )
            .await
            .unwrap();

        call.assert_async().await;
        assert_eq!(drive.generation, 2);
        assert_eq!(drive.previous_keys, vec![vec![3]]);
        assert!(!drive.needs_generation);
    }

    #[tokio::test]
    async fn a_generation_another_app_made_first_is_an_old_generation() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/generations", "00".repeat(30));
        coordinator
            .mock("POST", path.as_str())
            .with_status(409)
            .with_body(
                json!({ "error": "old_generation", "message": "the Drive is at generation 2" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let made = NewGeneration {
            generation: 2,
            workspace_generation: 1,
            wrapped_key: vec![1],
            previous_key: vec![2],
            agents: Vec::new(),
        };
        let err = client.add_generation(&drive(), &made).await.unwrap_err();

        assert!(matches!(err, CoordinatorError::OldGeneration(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_drive_the_account_does_not_own_is_not_found() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/head", "00".repeat(30));
        coordinator
            .mock("PUT", path.as_str())
            .with_status(404)
            .with_body(
                json!({ "error": "drive_not_found", "message": "your account has no Drive with ID 0xab" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client
            .move_head(&drive(), None, head(1), 1)
            .await
            .unwrap_err();

        assert!(matches!(err, CoordinatorError::DriveNotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_failed_submission_reports_the_status_and_message() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("POST", "/v1/commits")
            .with_status(502)
            .with_body(
                json!({ "error": "submission_failed", "message": "0G did not accept the Commit: insufficient funds" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client.submit_commit(&drive(), &packs()).await.unwrap_err();

        let text = err.to_string();
        assert!(
            text.contains("502") && text.contains("insufficient funds"),
            "{text}"
        );
    }
}
