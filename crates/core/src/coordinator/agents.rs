//! Agents at the Coordinator (SPEC §4.2, §5.6, ADR-0018).
//!
//! An Admin makes an Agent of a Workspace with the X25519 public key their Mac made for it,
//! and each chosen Drive's access and Drive Key sealed to that key. The Coordinator answers
//! with the Agent's Clerk API key, once. An Agent's Client calls with that key as its bearer
//! token, and sees the Drives it was made for with their sealed keys.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::Method;
use serde::{Deserialize, Serialize};

use super::{CoordinatorClient, CoordinatorError, DRIVE_TIMEOUT, HeadBody, from_hex, hex_bytes};
use crate::engine::Head;

/// What a caller may do with a Drive. Every Member reads and writes; an Agent may be made
/// read-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveAccess {
    /// Read and change it.
    ReadWrite,
    /// Only read it: its mount is read-only, and the Coordinator refuses its Head moves.
    ReadOnly,
}

/// One Drive an Agent is made for: its access, and its Drive Key sealed to the Agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentGrant {
    /// The Drive ID.
    pub drive_id: [u8; 32],
    /// What the Agent may do with it.
    pub access: DriveAccess,
    /// The Drive Key Generation `sealed_key` holds.
    pub generation: u32,
    /// The Drive Key, with the Drive's name, sealed to the Agent's public key with HPKE.
    pub sealed_key: Vec<u8>,
}

/// An Agent to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgent {
    /// What the Admin calls it.
    pub name: String,
    /// The X25519 public key its Drive Keys are sealed to.
    pub public_key: [u8; 32],
    /// The Drives it is made for.
    pub drives: Vec<AgentGrant>,
}

/// An Agent as the Admins of its Workspace see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRecord {
    /// The Agent's ID.
    pub agent_id: [u8; 16],
    /// The Workspace it belongs to.
    pub workspace_id: String,
    /// What the Admin called it.
    pub name: String,
    /// The X25519 public key its Drive Keys are sealed to.
    pub public_key: [u8; 32],
    /// Each Drive it uses, and what it may do with it.
    pub drives: Vec<([u8; 32], DriveAccess)>,
    /// When it was made.
    pub created_at: SystemTime,
    /// When it last called the Coordinator, to the minute, or `None` if it never has.
    pub last_connected_at: Option<SystemTime>,
}

/// A new Agent, and the Clerk API key it signs in with. The Coordinator shows the key only
/// once. `Debug` output leaves the key out.
#[derive(Clone, PartialEq, Eq)]
pub struct CreatedAgent {
    /// The Agent.
    pub agent: AgentRecord,
    /// Its Clerk API key.
    pub api_key: String,
}

impl std::fmt::Debug for CreatedAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedAgent")
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
}

/// A Drive as one of its Agents sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDriveRecord {
    /// The Workspace the Drive belongs to.
    pub workspace_id: String,
    /// The Drive ID.
    pub drive_id: [u8; 32],
    /// What the Agent may do with it.
    pub access: DriveAccess,
    /// The Drive Key Generation `sealed_key` holds.
    pub generation: u32,
    /// The Drive Key, with the Drive's name, sealed to the Agent.
    pub sealed_key: Vec<u8>,
    /// Each earlier Drive Key, encrypted under the Drive Key of the generation after it,
    /// oldest first (ADR-0017).
    pub previous_keys: Vec<Vec<u8>>,
    /// The Head, or `None` before the Drive's first Commit.
    pub head: Option<Head>,
}

/// The Drives an Agent was made for, as the Coordinator lists them to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDriveListing {
    /// The Agent's ID.
    pub agent_id: [u8; 16],
    /// Its Drives, in the order it was given them.
    pub drives: Vec<AgentDriveRecord>,
}

impl CoordinatorClient {
    /// The Agents of `workspace_id`, for one of its Admins.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the caller is not its Admin, the call fails, or its
    /// answer is malformed.
    pub async fn list_agents(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<AgentRecord>, CoordinatorError> {
        let path = format!("/v1/workspaces/{workspace_id}/agents");
        let listed: AgentList = self
            .call(Method::GET, &path, None::<&()>, DRIVE_TIMEOUT)
            .await?;
        listed.agents.into_iter().map(AgentBody::parse).collect()
    }

    /// Makes an Agent of `workspace_id`, and returns it with the Clerk API key it signs in
    /// with, which the Coordinator shows only now.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the caller is not the Workspace's Admin, a Drive is
    /// not the Workspace's, the call fails, or its answer is malformed.
    pub async fn create_agent(
        &self,
        workspace_id: &str,
        agent: &NewAgent,
    ) -> Result<CreatedAgent, CoordinatorError> {
        let body = NewAgentBody {
            name: &agent.name,
            public_key: hex_bytes(&agent.public_key),
            drives: agent
                .drives
                .iter()
                .map(|grant| GrantBody {
                    drive_id: hex_bytes(&grant.drive_id),
                    access: grant.access,
                    generation: grant.generation,
                    sealed_key: hex_bytes(&grant.sealed_key),
                })
                .collect(),
        };
        let path = format!("/v1/workspaces/{workspace_id}/agents");
        let created: CreatedBody = self
            .call(Method::POST, &path, Some(&body), DRIVE_TIMEOUT)
            .await?;
        Ok(CreatedAgent {
            agent: created.agent.parse()?,
            api_key: created.api_key,
        })
    }

    /// Removes the Agent `agent_id` of `workspace_id`: its API key stops working at once.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::AgentNotFound`] if the Workspace has no such Agent, or
    /// another [`CoordinatorError`] if the call fails.
    pub async fn remove_agent(
        &self,
        workspace_id: &str,
        agent_id: &[u8; 16],
    ) -> Result<(), CoordinatorError> {
        let path = format!(
            "/v1/workspaces/{workspace_id}/agents/{}",
            hex_bytes(agent_id)
        );
        self.send(Method::DELETE, &path, None::<&()>, DRIVE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// The Drives the signed-in Agent was made for, with their sealed keys and Heads.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::NotSignedIn`] if the Agent token is not accepted, as once
    /// the Agent is removed, or another [`CoordinatorError`] if the call fails or its answer
    /// is malformed.
    pub async fn list_agent_drives(&self) -> Result<AgentDriveListing, CoordinatorError> {
        let listed: AgentDriveList = self
            .call(Method::GET, "/v1/drives", None::<&()>, DRIVE_TIMEOUT)
            .await?;
        Ok(AgentDriveListing {
            agent_id: agent_id(&listed.agent_id)?,
            drives: listed
                .drives
                .into_iter()
                .map(AgentDriveBody::parse)
                .collect::<Result<_, _>>()?,
        })
    }

    /// One of the signed-in Agent's Drives, with its keys at the newest generation.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::DriveNotFound`] if the Agent has no such Drive, or another
    /// [`CoordinatorError`] if the call fails or its answer is malformed.
    pub async fn get_agent_drive(
        &self,
        drive_id: &[u8; 32],
    ) -> Result<AgentDriveRecord, CoordinatorError> {
        let path = format!("/v1/drives/{}", hex_bytes(drive_id));
        let drive: AgentDriveBody = self
            .call(Method::GET, &path, None::<&()>, DRIVE_TIMEOUT)
            .await?;
        drive.parse()
    }

    /// A Drive's Head now, for a Member or an Agent.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::DriveNotFound`] if the caller reaches no such Drive, or
    /// another [`CoordinatorError`] if the call fails.
    pub async fn drive_head(&self, drive_id: &[u8; 32]) -> Result<Option<Head>, CoordinatorError> {
        let path = format!("/v1/drives/{}", hex_bytes(drive_id));
        let drive: HeadOnly = self
            .call(Method::GET, &path, None::<&()>, DRIVE_TIMEOUT)
            .await?;
        Ok(drive.head.map(Head::from))
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NewAgentBody<'a> {
    name: &'a str,
    public_key: String,
    drives: Vec<GrantBody>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GrantBody {
    drive_id: String,
    access: DriveAccess,
    generation: u32,
    sealed_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatedBody {
    agent: AgentBody,
    api_key: String,
}

#[derive(Deserialize)]
struct AgentList {
    agents: Vec<AgentBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentBody {
    agent_id: String,
    workspace_id: String,
    name: String,
    public_key: String,
    drives: Vec<AgentDriveAccess>,
    created_at: u64,
    last_connected_at: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentDriveAccess {
    drive_id: String,
    access: DriveAccess,
}

impl AgentBody {
    fn parse(self) -> Result<AgentRecord, CoordinatorError> {
        Ok(AgentRecord {
            agent_id: agent_id(&self.agent_id)?,
            workspace_id: self.workspace_id,
            name: self.name,
            public_key: bytes32(&self.public_key, "public key")?,
            drives: self
                .drives
                .into_iter()
                .map(|d| Ok((bytes32(&d.drive_id, "Drive ID")?, d.access)))
                .collect::<Result<_, CoordinatorError>>()?,
            created_at: millis(self.created_at),
            last_connected_at: self.last_connected_at.map(millis),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentDriveList {
    agent_id: String,
    drives: Vec<AgentDriveBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentDriveBody {
    workspace_id: String,
    drive_id: String,
    access: DriveAccess,
    generation: u32,
    sealed_key: String,
    #[serde(default)]
    previous_keys: Vec<String>,
    head: Option<HeadBody>,
}

impl AgentDriveBody {
    fn parse(self) -> Result<AgentDriveRecord, CoordinatorError> {
        Ok(AgentDriveRecord {
            drive_id: bytes32(&self.drive_id, "Drive ID")?,
            workspace_id: self.workspace_id,
            access: self.access,
            generation: self.generation,
            sealed_key: from_hex(&self.sealed_key)?,
            previous_keys: super::parse_previous_keys(&self.previous_keys)?,
            head: self.head.map(Head::from),
        })
    }
}

/// Any Drive's answer, read only for its Head.
#[derive(Deserialize)]
struct HeadOnly {
    head: Option<HeadBody>,
}

fn agent_id(text: &str) -> Result<[u8; 16], CoordinatorError> {
    from_hex(text)?
        .try_into()
        .map_err(|_| CoordinatorError::BadResponse(format!("{text} is not an Agent ID")))
}

fn bytes32(text: &str, what: &str) -> Result<[u8; 32], CoordinatorError> {
    from_hex(text)?
        .try_into()
        .map_err(|_| CoordinatorError::BadResponse(format!("{text} is not a {what}")))
}

/// A time the Coordinator sends, in milliseconds since the Unix epoch.
fn millis(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

#[cfg(test)]
mod tests {
    use mockito::Matcher;
    use serde_json::json;

    use super::*;

    const ADMIN: &str = "admin-access-token";
    const AGENT_KEY: &str = "ak_agent_secret";

    fn agent_json() -> serde_json::Value {
        json!({
            "agentId": format!("0x{}", "0a".repeat(16)),
            "workspaceId": "user_alice",
            "name": "CI sandbox",
            "publicKey": format!("0x{}", "07".repeat(32)),
            "drives": [{ "driveId": format!("0x{}", "01".repeat(32)), "access": "read_only" }],
            "createdAt": 1_700_000_000_000_u64,
            "lastConnectedAt": null,
        })
    }

    fn agent_record() -> AgentRecord {
        AgentRecord {
            agent_id: [0x0a; 16],
            workspace_id: "user_alice".into(),
            name: "CI sandbox".into(),
            public_key: [7; 32],
            drives: vec![([1; 32], DriveAccess::ReadOnly)],
            created_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            last_connected_at: None,
        }
    }

    #[tokio::test]
    async fn making_an_agent_sends_its_key_and_sealed_drive_keys_and_returns_its_api_key() {
        let mut coordinator = mockito::Server::new_async().await;
        let call = coordinator
            .mock("POST", "/v1/workspaces/user_alice/agents")
            .match_header("authorization", format!("Bearer {ADMIN}").as_str())
            .match_body(Matcher::Json(json!({
                "name": "CI sandbox",
                "publicKey": format!("0x{}", "07".repeat(32)),
                "drives": [{
                    "driveId": format!("0x{}", "01".repeat(32)),
                    "access": "read_only",
                    "generation": 1,
                    "sealedKey": "0xbeef",
                }],
            })))
            .with_status(201)
            .with_body(json!({ "agent": agent_json(), "apiKey": AGENT_KEY }).to_string())
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), ADMIN.to_string());
        let created = client
            .create_agent(
                "user_alice",
                &NewAgent {
                    name: "CI sandbox".into(),
                    public_key: [7; 32],
                    drives: vec![AgentGrant {
                        drive_id: [1; 32],
                        access: DriveAccess::ReadOnly,
                        generation: 1,
                        sealed_key: vec![0xbe, 0xef],
                    }],
                },
            )
            .await
            .unwrap();

        call.assert_async().await;
        assert_eq!(created.agent, agent_record());
        assert_eq!(created.api_key, AGENT_KEY);
        assert!(!format!("{created:?}").contains(AGENT_KEY));
    }

    #[tokio::test]
    async fn listing_agents_reads_when_each_last_connected() {
        let mut coordinator = mockito::Server::new_async().await;
        let mut connected = agent_json();
        connected["lastConnectedAt"] = json!(1_700_000_060_000_u64);
        coordinator
            .mock("GET", "/v1/workspaces/user_alice/agents")
            .with_body(json!({ "agents": [agent_json(), connected] }).to_string())
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), ADMIN.to_string());
        let agents = client.list_agents("user_alice").await.unwrap();

        assert_eq!(agents[0], agent_record());
        assert_eq!(
            agents[1].last_connected_at,
            Some(UNIX_EPOCH + Duration::from_secs(1_700_000_060))
        );
    }

    #[tokio::test]
    async fn removing_an_agent_takes_the_empty_answer() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/workspaces/user_alice/agents/0x{}", "0a".repeat(16));
        let call = coordinator
            .mock("DELETE", path.as_str())
            .with_status(204)
            .create_async()
            .await;
        let missing = coordinator
            .mock(
                "DELETE",
                format!("/v1/workspaces/user_alice/agents/0x{}", "0b".repeat(16)).as_str(),
            )
            .with_status(404)
            .with_body(
                json!({ "error": "agent_not_found", "message": "no such Agent" }).to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), ADMIN.to_string());
        client
            .remove_agent("user_alice", &[0x0a; 16])
            .await
            .unwrap();
        let err = client
            .remove_agent("user_alice", &[0x0b; 16])
            .await
            .unwrap_err();

        call.assert_async().await;
        missing.assert_async().await;
        assert!(matches!(err, CoordinatorError::AgentNotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn an_agent_lists_its_drives_with_their_sealed_keys_and_access() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("GET", "/v1/drives")
            .match_header("authorization", format!("Bearer {AGENT_KEY}").as_str())
            .with_body(
                json!({ "agentId": format!("0x{}", "0a".repeat(16)), "drives": [{
                    "workspaceId": "user_alice", "driveId": format!("0x{}", "01".repeat(32)),
                    "access": "read_write", "generation": 1, "sealedKey": "0xbeef",
                    "head": { "txSeq": 42, "offset": 0, "length": 120 },
                }] })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), AGENT_KEY.to_string());
        let listing = client.list_agent_drives().await.unwrap();

        assert_eq!(listing.agent_id, [0x0a; 16]);
        let [drive] = listing.drives.as_slice() else {
            panic!("one Drive: {listing:?}");
        };
        assert_eq!(drive.access, DriveAccess::ReadWrite);
        assert_eq!(drive.sealed_key, [0xbe, 0xef]);
        assert_eq!(drive.head.map(|h| h.root.tx_seq.0), Some(42));
    }

    #[tokio::test]
    async fn an_agent_reads_one_drive_with_its_newest_sealed_key_and_the_previous_keys() {
        let mut coordinator = mockito::Server::new_async().await;
        let id = format!("0x{}", "01".repeat(32));
        coordinator
            .mock("GET", format!("/v1/drives/{id}").as_str())
            .match_header("authorization", format!("Bearer {AGENT_KEY}").as_str())
            .with_body(
                json!({ "workspaceId": "user_alice", "driveId": id, "access": "read_only",
                    "generation": 3, "sealedKey": "0xbeef", "previousKeys": ["0x01", "0x02"],
                    "head": null })
                .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), AGENT_KEY.to_string());
        let drive = client.get_agent_drive(&[1; 32]).await.unwrap();

        assert_eq!(drive.generation, 3);
        assert_eq!(drive.previous_keys, vec![vec![1], vec![2]]);
        assert_eq!(drive.access, DriveAccess::ReadOnly);
    }

    #[tokio::test]
    async fn a_read_only_agents_head_move_is_refused_as_read_only() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock(
                "PUT",
                format!("/v1/drives/0x{}/head", "01".repeat(32)).as_str(),
            )
            .with_status(403)
            .with_body(
                json!({ "error": "read_only", "message": "this Agent may only read" }).to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), AGENT_KEY.to_string());
        let head = Head {
            root: crate::manifest::Location {
                tx_seq: crate::storage::TxSeq(1),
                offset: 0,
                length: 1,
            },
        };
        let err = client.move_head(&[1; 32], None, head, 1).await.unwrap_err();

        assert!(matches!(err, CoordinatorError::ReadOnly(_)), "{err:?}");
    }
}
