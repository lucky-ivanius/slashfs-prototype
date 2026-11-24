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
//! account's X25519 public key. [`CoordinatorClient::list_workspaces`] reads the user's
//! Workspaces, each with its Workspace Key as the Coordinator keeps it, and
//! [`CoordinatorClient::create_personal_workspace`] sets up their personal one. A Drive's
//! state is its Drive Key wrapped under its Workspace Key, its Head, and its Writer Lease
//! (SPEC §5.6). [`CoordinatorClient::list_drives`] reads the Drives of the user's Workspaces,
//! [`CoordinatorClient::create_drive`] makes one, and [`CoordinatorClient::move_head`] moves a
//! Head by compare-and-swap, for the device holding the Writer Lease.
//! [`CoordinatorClient::claim_lease`] claims, renews or asks to take over the lease, and
//! [`CoordinatorClient::release_lease`] lets it go. Only the Members of a Drive's Workspace
//! can see or change it.
//!
//! Every call carries the user's Clerk sign-in token (from `slashfs login`) as a bearer
//! token. The client asks an [`AccessToken`] for it before each call, so a client that
//! lives for hours, like a mount's, keeps working as tokens expire. Getting and refreshing
//! the token is the [`AccessToken`]'s job.

use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::engine::Head;
use crate::lease::{LeaseClaim, LeaseHolder, LeaseStatus};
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
    /// The Drive Key, with the Drive's name, wrapped under the Workspace Key, as a Member's
    /// Mac sealed it.
    pub wrapped_key: Vec<u8>,
    /// The Head, or `None` before the Drive's first Commit.
    pub head: Option<Head>,
}

/// A Drive to create, with no Head yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDrive {
    /// The ID of the Workspace to create it in.
    pub workspace_id: String,
    /// The new Drive's ID.
    pub drive_id: [u8; 32],
    /// The Workspace's current Drive Key Generation, which `wrapped_key` was wrapped for.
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

/// A Workspace as the Coordinator keeps it for its Members (ADR-0016).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRecord {
    /// The Workspace ID: the account's Clerk user ID for a personal Workspace.
    pub workspace_id: String,
    /// Whether it is the user's personal Workspace.
    pub personal: bool,
    /// The current Drive Key Generation, from 1.
    pub generation: u32,
    /// The Workspace Key, wrapped under the account's Master Key.
    pub wrapped_key: Vec<u8>,
}

/// The signed-in user's Workspaces that are set up, as the Coordinator lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceListing {
    /// The user's Clerk user ID, which names their account.
    pub user_id: String,
    /// Every Workspace they are a Member of that is set up.
    pub workspaces: Vec<WorkspaceRecord>,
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

    /// The device asking to move the Head does not hold the Drive's Writer Lease, so the
    /// Head was not moved.
    #[error("{0}")]
    NotLeaseHolder(String),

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

    /// Moves the Drive's Head to `head`, if it is still `expected`, the Head the Commit
    /// started from (`None` before the Drive's first Commit), and `holder` holds the
    /// Writer Lease.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::HeadMoved`], with the current Head, if the Head moved in
    /// the meantime; [`CoordinatorError::NotLeaseHolder`] if `holder` does not hold the Writer
    /// Lease; [`CoordinatorError::DriveNotFound`] if the user owns no such Drive; or another
    /// [`CoordinatorError`] if the call fails.
    pub async fn move_head(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
        expected: Option<Head>,
        head: Head,
    ) -> Result<(), CoordinatorError> {
        let body = MoveHead {
            holder: hex_bytes(holder.as_bytes()),
            expected: expected.map(HeadBody::from),
            head: HeadBody::from(head),
        };
        let path = format!("/v1/drives/{}/head", hex_bytes(drive_id));
        let _: MovedHead = self
            .call(Method::PUT, &path, Some(&body), DRIVE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Claims the Drive's Writer Lease for `holder`, or renews it if `holder` holds it
    /// already (SPEC §5.6). With `take_over`, asks the device that holds it to hand it
    /// over. Returns who holds it, and the Head at that moment.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::DriveNotFound`] if the user owns no such Drive, or another
    /// [`CoordinatorError`] if the call fails.
    pub async fn claim_lease(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
        take_over: bool,
    ) -> Result<LeaseClaim, CoordinatorError> {
        let body = ClaimLease {
            holder: hex_bytes(holder.as_bytes()),
            take_over,
        };
        let path = format!("/v1/drives/{}/lease", hex_bytes(drive_id));
        let claim: LeaseBody = self
            .call(Method::PUT, &path, Some(&body), DRIVE_TIMEOUT)
            .await?;
        Ok(claim.into())
    }

    /// Lets go of the Drive's Writer Lease, if `holder` holds it. A device waiting to take
    /// it over gets it at once.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::DriveNotFound`] if the user owns no such Drive, or another
    /// [`CoordinatorError`] if the call fails.
    pub async fn release_lease(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
    ) -> Result<(), CoordinatorError> {
        let path = format!(
            "/v1/drives/{}/lease/{}",
            hex_bytes(drive_id),
            hex_bytes(holder.as_bytes())
        );
        let _: Released = self
            .call(Method::DELETE, &path, None::<&()>, DRIVE_TIMEOUT)
            .await?;
        Ok(())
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
        let url = format!("{}{path}", self.base_url);
        let unreachable = |source| CoordinatorError::Unreachable {
            url: url.clone(),
            source,
        };
        // The token source may block on the Keychain or a refresh.
        let token = Arc::clone(&self.token);
        let access_token = tokio::task::spawn_blocking(move || token.access_token())
            .await
            .map_err(|_| {
                CoordinatorError::NotSignedIn("reading the sign-in session failed".into())
            })?
            .map_err(CoordinatorError::NotSignedIn)?;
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
            return serde_json::from_str(&text)
                .map_err(|e| CoordinatorError::BadResponse(e.to_string()));
        }
        Err(refusal(status, &text))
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
        "head_moved" => CoordinatorError::HeadMoved {
            current: refusal.head.map(Head::from),
        },
        "not_lease_holder" => CoordinatorError::NotLeaseHolder(refusal.message),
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
    #[allow(dead_code, reason = "the answer is read only to check its shape")]
    public_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceList {
    user_id: String,
    workspaces: Vec<WorkspaceBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceBody {
    workspace_id: String,
    personal: bool,
    generation: u32,
    wrapped_key: String,
}

impl WorkspaceBody {
    fn parse(self) -> Result<WorkspaceRecord, CoordinatorError> {
        Ok(WorkspaceRecord {
            wrapped_key: from_hex(&self.wrapped_key)?,
            workspace_id: self.workspace_id,
            personal: self.personal,
            generation: self.generation,
        })
    }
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
    wrapped_key: String,
    head: Option<HeadBody>,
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
            wrapped_key: from_hex(&self.wrapped_key)?,
            head: self.head.map(Head::from),
        })
    }
}

#[derive(Serialize)]
struct MoveHead {
    holder: String,
    expected: Option<HeadBody>,
    head: HeadBody,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaimLease {
    holder: String,
    take_over: bool,
}

/// The answer to a lease claim:
/// `{ "status": "held" | "elsewhere" | "waiting", "handOver", "expiresInMs", "head" }`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LeaseBody {
    status: LeaseStatusBody,
    hand_over: bool,
    expires_in_ms: u64,
    head: Option<HeadBody>,
}

/// Who holds the lease, on the wire. Any other value is a bad response.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum LeaseStatusBody {
    Held,
    Elsewhere,
    Waiting,
}

impl From<LeaseBody> for LeaseClaim {
    fn from(body: LeaseBody) -> Self {
        let expires_in = Duration::from_millis(body.expires_in_ms);
        let status = match body.status {
            LeaseStatusBody::Held => LeaseStatus::Held {
                hand_over: body.hand_over,
            },
            LeaseStatusBody::Elsewhere => LeaseStatus::Elsewhere { expires_in },
            LeaseStatusBody::Waiting => LeaseStatus::Waiting { expires_in },
        };
        Self {
            status,
            head: body.head.map(Head::from),
        }
    }
}

#[derive(Deserialize)]
struct Released {
    #[allow(dead_code, reason = "the answer is read only to check its shape")]
    status: String,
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
                      "generation": 3, "wrappedKey": "0x01",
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
                    wrapped_key: vec![0xaa, 0xbb],
                    head: None,
                },
                DriveRecord {
                    workspace_id: "org_team".to_string(),
                    drive_id: [0xcd; 32],
                    generation: 3,
                    wrapped_key: vec![1],
                    head: Some(head(42)),
                },
            ]
        );
    }

    #[tokio::test]
    async fn listing_workspaces_reads_each_generation_and_wrapped_key() {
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
                generation: 1,
                wrapped_key: vec![0xaa, 0xbb],
            }]
        );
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

    /// The holder the lease tests use, and its hex as the Coordinator sees it.
    fn holder() -> (LeaseHolder, String) {
        let bytes = [0x5a; 32];
        (
            LeaseHolder::from_bytes(bytes),
            format!("0x{}", "5a".repeat(32)),
        )
    }

    #[tokio::test]
    async fn moving_the_head_names_the_lease_holder_the_head_it_expects_and_the_new_one() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/head", "00".repeat(30));
        let (holder, holder_hex) = holder();
        let call = coordinator
            .mock("PUT", path.as_str())
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(json!({
                "holder": holder_hex,
                "expected": null,
                "head": { "txSeq": 42, "offset": 4096, "length": 120 },
            })))
            .with_body(
                json!({ "head": { "txSeq": 42, "offset": 4096, "length": 120 } }).to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        client
            .move_head(&drive(), &holder, None, head(42))
            .await
            .unwrap();

        call.assert_async().await;
    }

    #[tokio::test]
    async fn a_head_move_from_a_device_without_the_lease_is_its_own_error() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/head", "00".repeat(30));
        coordinator
            .mock("PUT", path.as_str())
            .with_status(409)
            .with_body(
                json!({ "error": "not_lease_holder", "message": "this device does not hold the Drive's Writer Lease" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client
            .move_head(&drive(), &holder().0, None, head(1))
            .await
            .unwrap_err();

        assert!(
            matches!(err, CoordinatorError::NotLeaseHolder(_)),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn claiming_the_lease_names_the_holder_and_reads_who_holds_it_and_the_head() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/lease", "00".repeat(30));
        let (holder, holder_hex) = holder();
        let answers = [
            (
                false,
                json!({ "status": "held", "handOver": true, "expiresInMs": 120_000, "head": null }),
                LeaseClaim {
                    status: LeaseStatus::Held { hand_over: true },
                    head: None,
                },
            ),
            (
                false,
                json!({ "status": "elsewhere", "handOver": false, "expiresInMs": 61_500,
                        "head": { "txSeq": 42, "offset": 4096, "length": 120 } }),
                LeaseClaim {
                    status: LeaseStatus::Elsewhere {
                        expires_in: Duration::from_millis(61_500),
                    },
                    head: Some(head(42)),
                },
            ),
            (
                true,
                json!({ "status": "waiting", "handOver": false, "expiresInMs": 5, "head": null }),
                LeaseClaim {
                    status: LeaseStatus::Waiting {
                        expires_in: Duration::from_millis(5),
                    },
                    head: None,
                },
            ),
        ];
        for (take_over, answer, expected) in answers {
            let call = coordinator
                .mock("PUT", path.as_str())
                .match_header("authorization", format!("Bearer {TOKEN}").as_str())
                .match_body(Matcher::Json(
                    json!({ "holder": holder_hex, "takeOver": take_over }),
                ))
                .with_body(answer.to_string())
                .create_async()
                .await;

            let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
            let claim = client
                .claim_lease(&drive(), &holder, take_over)
                .await
                .unwrap();

            call.assert_async().await;
            assert_eq!(claim, expected);
            call.remove_async().await;
        }
    }

    #[tokio::test]
    async fn an_unknown_lease_status_is_a_bad_response() {
        let mut coordinator = mockito::Server::new_async().await;
        let path = format!("/v1/drives/0xab{}01/lease", "00".repeat(30));
        coordinator
            .mock("PUT", path.as_str())
            .with_body(
                json!({ "status": "borrowed", "handOver": false, "expiresInMs": 1, "head": null })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        let err = client
            .claim_lease(&drive(), &holder().0, false)
            .await
            .unwrap_err();

        assert!(matches!(err, CoordinatorError::BadResponse(_)), "{err:?}");
    }

    #[tokio::test]
    async fn releasing_the_lease_names_the_holder() {
        let mut coordinator = mockito::Server::new_async().await;
        let (holder, holder_hex) = holder();
        let path = format!("/v1/drives/0xab{}01/lease/{holder_hex}", "00".repeat(30));
        let call = coordinator
            .mock("DELETE", path.as_str())
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .with_body(json!({ "status": "handed_over" }).to_string())
            .create_async()
            .await;

        let client = CoordinatorClient::new(&coordinator.url(), TOKEN.to_string());
        client.release_lease(&drive(), &holder).await.unwrap();

        call.assert_async().await;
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
            .move_head(&drive(), &holder().0, Some(head(41)), head(42))
            .await
            .unwrap_err();

        assert!(
            matches!(err, CoordinatorError::HeadMoved { current: Some(h) } if h == head(43)),
            "{err:?}"
        );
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
            .move_head(&drive(), &holder().0, None, head(1))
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
