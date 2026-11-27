//! The Coordinator client (SPEC §4.2).
//!
//! The Coordinator pays for every 0G transaction, so the client holds no wallet. For each
//! Commit the client sends the Drive ID and each Pack's `length` and Merkle `nodes`, which
//! only the client can compute because the Coordinator never sees Pack bytes. The Coordinator
//! builds the Flow submissions, sends them in one `batchSubmit` from the sponsor wallet,
//! and answers with the transaction hash and each Pack's sequence number, read from the
//! transaction's `Submit` events. The client never parses a receipt.
//!
//! The Coordinator also keeps each account's public key, each Workspace's state and each
//! Drive's state (SPEC §4.2, ADR-0016). [`CoordinatorClient::set_account_key`] stores the
//! account's X25519 public key. [`CoordinatorClient::get_account`] reads it back, with how
//! many devices have opened the account's Drives and whether the user copied their
//! Recovery Key, which [`CoordinatorClient::record_device`] and
//! [`CoordinatorClient::mark_recovery_key_copied`] record (SPEC §5.8).
//! [`CoordinatorClient::list_workspaces`] reads the user's Workspaces, each with its
//! Workspace Key as the Coordinator keeps it for them, and
//! [`CoordinatorClient::create_personal_workspace`] sets up their personal one. Shared
//! Workspaces are Clerk Organizations, made and joined through the calls in `workspaces`
//! ([`CoordinatorClient::create_shared_workspace`], [`CoordinatorClient::add_member`]). A
//! Drive's
//! state is its Drive Key wrapped under its Workspace Key, and its Head.
//! [`CoordinatorClient::list_drives`] reads the Drives of the user's Workspaces,
//! [`CoordinatorClient::get_drive`] reads one, [`CoordinatorClient::create_drive`] makes one,
//! and [`CoordinatorClient::move_head`] moves a Head by compare-and-swap. Several writers may
//! move one Drive's Head; the one whose swap loses merges and tries again (SPEC §5.6). Only
//! the Members of a Drive's Workspace can see or change it.
//!
//! Every call carries the user's Clerk sign-in token (from `slashfs login`) as a bearer
//! token. The client asks an [`AccessToken`] for it before each call, so a client that
//! lives for hours, like a mount's, keeps working as tokens expire. Getting and refreshing
//! the token is the [`AccessToken`]'s job.
//!
//! An Admin's Client makes, lists and removes a Workspace's Agents
//! ([`CoordinatorClient::create_agent`], [`CoordinatorClient::list_agents`],
//! [`CoordinatorClient::remove_agent`]). An Agent's Client signs in with the Agent's Clerk
//! API key in place of a sign-in token, and reads the Drives it was made for with
//! [`CoordinatorClient::list_agent_drives`] (ADR-0018).
//!
//! [`CoordinatorClient::live_sync`] opens Live Sync, the WebSocket on which a Drive's
//! Durable Object pushes each Head move to a mount (SPEC §5.6, [`LiveSync`]).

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

/// How long one Commit call may take. The Coordinator waits up to 60 s for the receipt.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a call about a Drive's state may take. Each is a few Durable Object reads.
const DRIVE_TIMEOUT: Duration = Duration::from_secs(30);

/// One subtree root of a Pack's 0G Merkle tree, covering 2^`height` sectors (SPEC §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionNode {
    /// The subtree's Merkle root.
    pub root: [u8; 32],
    /// The subtree's height: it covers 2^`height` 256-byte sectors.
    pub height: u32,
}

impl From<&slashfs_zg::SubmissionNode> for SubmissionNode {
    /// A node of the Pack's tree as `slashfs-zg` computes it, in the Coordinator's terms.
    fn from(node: &slashfs_zg::SubmissionNode) -> Self {
        Self {
            root: node.root,
            height: node.height,
        }
    }
}

/// What the Coordinator needs to know about one Pack: its size and its Merkle `nodes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackSubmission {
    /// The Pack's size in bytes.
    pub length: u64,
    /// The Pack's subtree roots, tallest first.
    pub nodes: Vec<SubmissionNode>,
}

/// Where a Commit landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitReceipt {
    /// The Commit's Flow transaction, `0x`-prefixed hex.
    pub tx_hash: String,
    /// Each Pack's sequence number, in the order the Packs were sent.
    pub tx_seqs: Vec<TxSeq>,
}

/// A Drive as the Coordinator keeps it for the Members of its Workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveRecord {
    /// The ID of the Workspace the Drive belongs to.
    pub workspace_id: String,
    /// The Drive ID.
    pub drive_id: [u8; 32],
    /// The Drive Key Generation `wrapped_key` holds, from 1.
    pub generation: u32,
    /// The generation of the Workspace Key `wrapped_key` is wrapped under, from 1. Only a
    /// shared Workspace has more than one (ADR-0017).
    pub workspace_generation: u32,
    /// The Drive Key, with the Drive's name, wrapped under the Workspace Key, as a Member's
    /// Mac sealed it.
    pub wrapped_key: Vec<u8>,
    /// Each earlier Drive Key, encrypted under the Drive Key of the generation after it,
    /// oldest first (ADR-0017). Empty at the first generation.
    pub previous_keys: Vec<Vec<u8>>,
    /// Whether someone lost access to the Drive since `generation` was made, so a Member's
    /// app should make the next one.
    pub needs_generation: bool,
    /// The Agents the next generation must be sealed to, while `needs_generation`.
    pub agents: Vec<DriveAgent>,
    /// The Head, or `None` before the Drive's first Commit.
    pub head: Option<Head>,
}

/// An Agent that uses a Drive, which a new Drive Key Generation is sealed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriveAgent {
    /// The Agent's ID.
    pub agent_id: [u8; 16],
    /// The X25519 public key its Drive Keys are sealed to.
    pub public_key: [u8; 32],
}

/// A new Drive Key Generation for a Drive, as a Member's app makes it (ADR-0017).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewGeneration {
    /// The new generation: the Drive's current one plus 1.
    pub generation: u32,
    /// The generation of the Workspace Key `wrapped_key` is wrapped under: the Workspace's
    /// newest.
    pub workspace_generation: u32,
    /// The new Drive Key, with the Drive's name, wrapped under the Workspace Key for it.
    pub wrapped_key: Vec<u8>,
    /// The Drive's previous Drive Key, encrypted under the new one.
    pub previous_key: Vec<u8>,
    /// The new Drive Key sealed to each of the Drive's Agents, with HPKE.
    pub agents: Vec<SealedForAgent>,
}

/// A new Drive Key sealed to one Agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedForAgent {
    /// The Agent's ID.
    pub agent_id: [u8; 16],
    /// The Drive Key, with the Drive's name, sealed to the Agent's public key.
    pub sealed_key: Vec<u8>,
}

/// A Drive to create, with no Head yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDrive {
    /// The ID of the Workspace to create it in.
    pub workspace_id: String,
    /// The new Drive's ID.
    pub drive_id: [u8; 32],
    /// The Workspace Key's current generation, which `wrapped_key` was wrapped under. The
    /// Drive starts at the first Drive Key Generation.
    pub generation: u32,
    /// The Drive Key, with the Drive's name, wrapped under the Workspace Key.
    pub wrapped_key: Vec<u8>,
}

/// The Drives of the signed-in user's Workspaces, as the Coordinator lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveListing {
    /// The user's Clerk user ID, which names their account.
    pub user_id: String,
    /// Every Drive in their Workspaces.
    pub drives: Vec<DriveRecord>,
}

/// A Workspace as the Coordinator keeps it for one of its Members (ADR-0016).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRecord {
    /// The Workspace ID: the account's Clerk user ID for a personal Workspace, the Clerk
    /// Organization's ID for a shared one.
    pub workspace_id: String,
    /// Whether it is the user's personal Workspace.
    pub personal: bool,
    /// The shared Workspace's name, as its Clerk Organization has it. `None` for the personal
    /// Workspace.
    pub name: Option<String>,
    /// Whether the user is one of its Admins, who add its Members and Agents. The user is
    /// the Admin of their personal Workspace.
    pub admin: bool,
    /// The current generation of the Workspace Key, from 1.
    pub generation: u32,
    /// The Workspace Key as this account opens it: wrapped under the Master Key in the
    /// personal Workspace, sealed to the account's public key in a shared one. `None` in a
    /// shared Workspace until an Admin seals the current generation to the account.
    pub key: Option<Vec<u8>>,
    /// Each earlier Workspace Key, encrypted under the Workspace Key of the generation after
    /// it, oldest first (ADR-0017). Empty at the first generation.
    pub previous_keys: Vec<Vec<u8>>,
    /// Whether a Member was removed since `generation` was made, so a Member's app should
    /// make the next one.
    pub needs_generation: bool,
    /// The Members the next generation must be sealed to, while `needs_generation`.
    pub members: Vec<WorkspaceMember>,
    /// For an Admin of a shared Workspace, the Members who joined and wait for an Admin's
    /// app to seal the Workspace Key to them (ADR-0022). Empty while `needs_generation`.
    pub new_members: Vec<WorkspaceMember>,
}

/// A Member of a shared Workspace, which a new Workspace Key is sealed to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceMember {
    /// The Member's Clerk user ID.
    pub user_id: String,
    /// The X25519 public key of their account.
    pub public_key: [u8; 32],
}

/// A new generation of a shared Workspace's Workspace Key, as a Member's app makes it once a
/// Member was removed (ADR-0017).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorkspaceGeneration {
    /// The new generation: the Workspace's current one plus 1.
    pub generation: u32,
    /// The Workspace's previous Workspace Key, encrypted under the new one.
    pub previous_key: Vec<u8>,
    /// The new Workspace Key sealed to each remaining Member, with HPKE.
    pub members: Vec<SealedForMember>,
}

/// A new Workspace Key sealed to one Member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedForMember {
    /// The Member's Clerk user ID.
    pub user_id: String,
    /// The Workspace Key sealed to their account's public key.
    pub sealed_key: Vec<u8>,
}

/// The signed-in user's Workspaces that are set up, as the Coordinator lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceListing {
    /// The user's Clerk user ID, which names their account.
    pub user_id: String,
    /// Every Workspace they are a Member of that is set up, the personal one first.
    pub workspaces: Vec<WorkspaceRecord>,
    /// Whether Clerk lets the user make shared Workspaces. The alpha turns this off.
    pub can_create_workspaces: bool,
}

/// The signed-in account, as the Coordinator keeps it (SPEC §4.2, §5.8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRecord {
    /// The account's Clerk user ID.
    pub user_id: String,
    /// The account's X25519 public key, or `None` before a device set the account up.
    pub public_key: Option<[u8; 32]>,
    /// How many devices have opened the account's Drives, by their random device IDs.
    pub devices: u32,
    /// Whether the user has copied their Recovery Key on any device.
    pub recovery_key_copied: bool,
}

/// Why the Coordinator refused or failed a call.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CoordinatorError {
    /// The sign-in token is missing, expired or not accepted. The message says to run
    /// `slashfs login`.
    #[error("the Coordinator did not accept your sign-in: {0}")]
    NotSignedIn(String),

    /// The user's account has no Drive with this ID. A Drive another account owns looks
    /// the same.
    #[error("{0}")]
    DriveNotFound(String),

    /// A new Drive's ID is already in use.
    #[error("{0}")]
    DriveExists(String),

    /// The user's personal Workspace was set up already, with another Workspace Key.
    #[error("{0}")]
    WorkspaceExists(String),

    /// The account was set up already with another Master Key, whose public key the
    /// Coordinator keeps.
    #[error("{0}")]
    AccountKeyExists(String),

    /// The Head is no longer the one the Commit started from, so it was not moved.
    #[error("the Drive's Head moved since this Commit started")]
    HeadMoved {
        /// Where the Head is now.
        current: Option<Head>,
    },

    /// The Coordinator refused or failed the call for another reason.
    #[error("the Coordinator refused the call (HTTP {status}): {message}")]
    Refused {
        /// The HTTP status.
        status: u16,
        /// The Coordinator's explanation.
        message: String,
    },

    /// The Coordinator could not be reached, or did not answer in time.
    #[error("could not reach the Coordinator at {url}")]
    Unreachable {
        /// The URL that was called.
        url: String,
        /// What went wrong.
        #[source]
        source: reqwest::Error,
    },

    /// The Coordinator answered with something this client cannot read.
    #[error("the Coordinator sent an answer slashfs cannot read: {0}")]
    BadResponse(String),

    /// The caller is a read-only Agent, which can't change the Drive (ADR-0018).
    #[error("{0}")]
    ReadOnly(String),

    /// The Drive is at another Drive Key Generation than the call was for (ADR-0017): a
    /// Head move was sealed with an older one, or another app made the new generation first.
    #[error("{0}")]
    OldGeneration(String),

    /// A new Drive Key Generation was not sealed to exactly the Drive's Agents: one was added
    /// or removed since the Drive was read.
    #[error("{0}")]
    AgentsChanged(String),

    /// A new Workspace Key was not sealed to exactly the Workspace's Members: one was added
    /// or removed since the Workspace was read.
    #[error("{0}")]
    MembersChanged(String),

    /// The Workspace has no Agent with this ID.
    #[error("{0}")]
    AgentNotFound(String),

    /// The user is no Member of this Workspace, or it isn't set up. A Workspace another
    /// account belongs to looks the same.
    #[error("{0}")]
    WorkspaceNotFound(String),

    /// The user is a Member of the Workspace but not one of its Admins, who alone add its
    /// Members and Agents.
    #[error("{0}")]
    NotAdmin(String),

    /// Clerk doesn't let the user make shared Workspaces, as in the alpha.
    #[error("{0}")]
    WorkspacesOff(String),

    /// The account has never set slashfs up, so it has no public key a Workspace Key could
    /// be sealed to yet.
    #[error("{0}")]
    AccountNotSetUp(String),

    /// No invitation to this Workspace was sent to any of the account's verified email
    /// addresses, or it was declined (ADR-0022).
    #[error("{0}")]
    InvitationNotFound(String),

    /// The email address has as many invitations waiting as it may keep.
    #[error("{0}")]
    TooManyInvitations(String),

    /// Clerk doesn't count the account as a Member of the Workspace, as before it accepts an
    /// invitation, so no Workspace Key is sealed to it.
    #[error("{0}")]
    MemberNotFound(String),

    /// The Live Sync connection could not open, or it was lost (SPEC §5.6).
    #[error("the Live Sync connection to the Coordinator failed: {0}")]
    LiveSync(String),
}

/// Where a [`CoordinatorClient`] gets the user's sign-in token, once per call.
///
/// It is called on a thread that may block, so it may read the Keychain or refresh the
/// token over the network.
pub trait AccessToken: Send + Sync {
    /// A sign-in token that is good for at least one call.
    ///
    /// # Errors
    ///
    /// Returns a message telling the user how to sign in again if there is no usable
    /// token.
    fn access_token(&self) -> Result<String, String>;
}

/// A token that never changes, for a client used only briefly.
struct FixedToken(String);

impl AccessToken for FixedToken {
    fn access_token(&self) -> Result<String, String> {
        Ok(self.0.clone())
    }
}

/// Talks to the Coordinator on behalf of one signed-in user.
#[derive(Clone)]
pub struct CoordinatorClient {
    http: reqwest::Client,
    base_url: String,
    token: Arc<dyn AccessToken>,
}

impl std::fmt::Debug for CoordinatorClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        f.debug_struct("CoordinatorClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl CoordinatorClient {
    /// A client for the Coordinator at `base_url`, signed in with `access_token` for as long
    /// as it lasts.
    #[must_use]
    pub fn new(base_url: &str, access_token: String) -> Self {
        Self::with_token(base_url, Arc::new(FixedToken(access_token)))
    }

    /// A client for the Coordinator at `base_url` that asks `token` for the sign-in token
    /// before each call.
    #[must_use]
    pub fn with_token(base_url: &str, token: Arc<dyn AccessToken>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
        }
    }

    /// Asks the Coordinator to submit one Commit's Packs, and returns the transaction hash and
    /// each Pack's sequence number.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the user is not signed in, does not own the Drive, the
    /// Coordinator cannot be reached, or the submission fails.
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

    /// Every Drive in the user's Workspaces, and which account they are signed in as.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the user is not signed in, the Coordinator cannot be
    /// reached, or its answer is malformed.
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

    /// Creates a Drive in one of the user's Workspaces, with its Drive Key wrapped under the
    /// Workspace Key. It has no Head until its first Commit.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::DriveExists`] if the ID is taken, or another
    /// [`CoordinatorError`] if the call fails.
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

    /// Every Workspace the user is a Member of that is set up, and which account they are
    /// signed in as.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the user is not signed in, the Coordinator cannot be
    /// reached, or its answer is malformed.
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

    /// Sets up the user's personal Workspace, at the first Drive Key Generation, with its
    /// Workspace Key wrapped under their Master Key. The same key again changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::WorkspaceExists`] if it was set up with another key, or
    /// another [`CoordinatorError`] if the call fails.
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

    /// Stores the account's X25519 public key, at its first sign-in with a Master Key. The
    /// same key again changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::AccountKeyExists`] if the account was set up with another
    /// Master Key, or another [`CoordinatorError`] if the call fails.
    pub async fn set_account_key(&self, public_key: &[u8; 32]) -> Result<(), CoordinatorError> {
        let body = AccountKey {
            public_key: hex_bytes(public_key),
        };
        let _: AccountBody = self
            .call(Method::PUT, "/v1/account/key", Some(&body), DRIVE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// The signed-in account: its public key, how many devices have opened its Drives and
    /// whether the user copied their Recovery Key.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the call fails or its answer is malformed.
    pub async fn get_account(&self) -> Result<AccountRecord, CoordinatorError> {
        let account: AccountBody = self
            .call(Method::GET, "/v1/account", None::<&()>, DRIVE_TIMEOUT)
            .await?;
        account.parse()
    }

    /// Records that the device with random ID `device_id` opened one of the account's
    /// Drives. Recording a device again changes nothing.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the call fails or its answer is malformed.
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

    /// Records that the user copied their Recovery Key. Recording it again changes nothing.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the call fails or its answer is malformed.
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

    /// One Drive of the user's Workspaces, with its Head now.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::DriveNotFound`] if the user reaches no such Drive, or
    /// another [`CoordinatorError`] if the call fails or its answer is malformed.
    pub async fn get_drive(&self, drive_id: &[u8; 32]) -> Result<DriveRecord, CoordinatorError> {
        let path = format!("/v1/drives/{}", hex_bytes(drive_id));
        let drive: DriveBody = self
            .call(Method::GET, &path, None::<&()>, DRIVE_TIMEOUT)
            .await?;
        drive.parse()
    }

    /// Moves the Drive's Head to `head`, if it is still `expected`, the Head the Commit
    /// started from (`None` before the Drive's first Commit). `generation` is the Drive Key
    /// Generation the Commit was sealed with.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::HeadMoved`], with the current Head, if the Head moved in
    /// the meantime; [`CoordinatorError::OldGeneration`] if the Drive is at another
    /// generation; [`CoordinatorError::DriveNotFound`] if the user owns no such Drive; or
    /// another [`CoordinatorError`] if the call fails.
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

    /// Stores the next Drive Key Generation of a Drive that needs one, if the Drive is still
    /// at the generation before it (ADR-0017). Only a Member makes one.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::OldGeneration`] if another app made it first, or the
    /// Drive needs none; [`CoordinatorError::AgentsChanged`] if the Drive's Agents are not
    /// the ones it was sealed to; or another [`CoordinatorError`] if the call fails.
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

    /// Calls the Coordinator and reads its JSON answer, turning a refusal into a
    /// [`CoordinatorError`].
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

    /// Calls the Coordinator and returns the text of a successful answer, turning a refusal
    /// into a [`CoordinatorError`].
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

    /// The sign-in token for one call.
    async fn access_token(&self) -> Result<String, CoordinatorError> {
        // The token source may block on the Keychain or a refresh.
        let token = Arc::clone(&self.token);
        tokio::task::spawn_blocking(move || token.access_token())
            .await
            .map_err(|_| {
                CoordinatorError::NotSignedIn("reading the sign-in session failed".into())
            })?
            .map_err(CoordinatorError::NotSignedIn)
    }
}

/// The error for a Coordinator answer that is not a success.
fn refusal(status: reqwest::StatusCode, text: &str) -> CoordinatorError {
    // The Coordinator names each refusal with a stable code; the status alone is ambiguous.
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
        "account_not_set_up" => CoordinatorError::AccountNotSetUp(refusal.message),
        "invitation_not_found" => CoordinatorError::InvitationNotFound(refusal.message),
        "too_many_invitations" => CoordinatorError::TooManyInvitations(refusal.message),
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
    /// The current Head, on a `head_moved` refusal.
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

/// A Workspace on the wire. A personal one has `wrappedKey`; a shared one has `sealedKey`,
/// null until an Admin seals it to the caller.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceBody {
    workspace_id: String,
    personal: bool,
    #[serde(default)]
    name: Option<String>,
    /// A Coordinator made before shared Workspaces sends none: every Workspace was the
    /// caller's own.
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
    /// A Coordinator made before Members could be removed sends none: every Drive Key was
    /// wrapped under the Workspace's first Workspace Key.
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

/// The previous keys of a Drive's chain, from hex.
fn parse_previous_keys(keys: &[String]) -> Result<Vec<Vec<u8>>, CoordinatorError> {
    keys.iter().map(|k| from_hex(k)).collect()
}

/// `N` bytes of 0x-prefixed hex, naming `what` if they aren't.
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

/// A Head on the wire: `{ "txSeq": 42, "offset": 0, "length": 120 }`.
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

    /// Hands out `token-1`, `token-2`, ... one per call, as tokens refreshed over a long
    /// mount would be.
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
