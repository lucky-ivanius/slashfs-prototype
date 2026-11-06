//! The Relayer client (SPEC §4.2).
//!
//! The Relayer pays for every 0G transaction, so the client holds no wallet. For each
//! Commit the client sends the Drive ID and each Pack's `length` and Merkle `nodes`, which
//! only the client can compute because the Relayer never sees Pack bytes. The Relayer
//! builds the Flow submissions, sends them in one `batchSubmit` from the sponsor wallet,
//! and answers with the transaction hash and each Pack's sequence number, read from the
//! transaction's `Submit` events. The client never parses a receipt.
//!
//! Every call carries the user's Clerk sign-in token (from `slashfs login`) as a bearer
//! token. This module only uses the token; getting and refreshing it is the caller's job.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::storage::TxSeq;

/// How long one Commit call may take. The Relayer waits up to 60 s for the receipt.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(120);

/// One subtree root of a Pack's 0G Merkle tree, covering 2^`height` sectors (SPEC §7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmissionNode {
    /// The subtree's Merkle root.
    pub root: [u8; 32],
    /// The subtree's height: it covers 2^`height` 256-byte sectors.
    pub height: u32,
}

impl From<&slashfs_zg::SubmissionNode> for SubmissionNode {
    /// A node of the Pack's tree as `slashfs-zg` computes it, in the Relayer's terms.
    fn from(node: &slashfs_zg::SubmissionNode) -> Self {
        Self {
            root: node.root,
            height: node.height,
        }
    }
}

/// What the Relayer needs to know about one Pack: its size and its Merkle `nodes`.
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

/// Why the Relayer did not pay for a Commit.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RelayerError {
    /// The sign-in token is missing, expired or not accepted. The message says to run
    /// `slashfs login`.
    #[error("the Relayer did not accept your sign-in: {0}")]
    NotSignedIn(String),

    /// The Commit would take the user past their quota. Nothing was sent.
    #[error("over quota: {0}")]
    QuotaExceeded(String),

    /// The Relayer refused or failed the Commit for another reason.
    #[error("the Relayer could not submit the Commit (HTTP {status}): {message}")]
    Refused {
        /// The HTTP status.
        status: u16,
        /// The Relayer's explanation.
        message: String,
    },

    /// The Relayer could not be reached, or did not answer in time.
    #[error("could not reach the Relayer at {url}")]
    Unreachable {
        /// The URL that was called.
        url: String,
        /// What went wrong.
        #[source]
        source: reqwest::Error,
    },

    /// The Relayer answered with something this client cannot read.
    #[error("the Relayer sent an answer slashfs cannot read: {0}")]
    BadResponse(String),
}

/// Talks to the Relayer on behalf of one signed-in user.
#[derive(Clone)]
pub struct RelayerClient {
    http: reqwest::Client,
    commits_url: String,
    access_token: String,
}

impl std::fmt::Debug for RelayerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        f.debug_struct("RelayerClient")
            .field("commits_url", &self.commits_url)
            .finish_non_exhaustive()
    }
}

impl RelayerClient {
    /// A client for the Relayer at `base_url`, signed in with `access_token`.
    #[must_use]
    pub fn new(base_url: &str, access_token: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            commits_url: format!("{}/v1/commits", base_url.trim_end_matches('/')),
            access_token,
        }
    }

    /// Asks the Relayer to submit one Commit's Packs, and returns the transaction hash and
    /// each Pack's sequence number.
    ///
    /// # Errors
    ///
    /// Returns a [`RelayerError`] if the user is not signed in, is over quota, the Relayer
    /// cannot be reached, or the submission fails.
    pub async fn submit_commit(
        &self,
        drive_id: &[u8; 32],
        packs: &[PackSubmission],
    ) -> Result<CommitReceipt, RelayerError> {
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
        let unreachable = |source| RelayerError::Unreachable {
            url: self.commits_url.clone(),
            source,
        };
        let response = self
            .http
            .post(&self.commits_url)
            .bearer_auth(&self.access_token)
            .timeout(COMMIT_TIMEOUT)
            .json(&body)
            .send()
            .await
            .map_err(unreachable)?;

        let status = response.status();
        let text = response.text().await.map_err(unreachable)?;
        if status.is_success() {
            let landed: CommitResponse = serde_json::from_str(&text)
                .map_err(|e| RelayerError::BadResponse(e.to_string()))?;
            return Ok(CommitReceipt {
                tx_hash: landed.tx_hash,
                tx_seqs: landed.tx_seqs.into_iter().map(TxSeq).collect(),
            });
        }
        // The Relayer names each refusal with a stable code; the status alone is ambiguous.
        let refusal = serde_json::from_str::<ErrorResponse>(&text).unwrap_or(ErrorResponse {
            error: String::new(),
            message: status.to_string(),
        });
        Err(match refusal.error.as_str() {
            "not_signed_in" => RelayerError::NotSignedIn(refusal.message),
            "quota_exceeded" => RelayerError::QuotaExceeded(refusal.message),
            _ => RelayerError::Refused {
                status: status.as_u16(),
                message: refusal.message,
            },
        })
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
}

fn hex_bytes(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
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
        let mut relayer = mockito::Server::new_async().await;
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
        let call = relayer
            .mock("POST", "/v1/commits")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(expected_body))
            .with_body(
                json!({ "txHash": "0xfeed", "txSeqs": [41, 42], "usedBytes": 1, "quotaBytes": 2 })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = RelayerClient::new(&relayer.url(), TOKEN.to_string());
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
        let mut relayer = mockito::Server::new_async().await;
        relayer
            .mock("POST", "/v1/commits")
            .with_status(401)
            .with_body(
                json!({ "error": "not_signed_in", "message": "the sign-in token has expired; run `slashfs login`" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = RelayerClient::new(&relayer.url(), TOKEN.to_string());
        let err = client.submit_commit(&drive(), &packs()).await.unwrap_err();

        assert!(matches!(err, RelayerError::NotSignedIn(_)), "{err:?}");
        assert!(err.to_string().contains("slashfs login"), "{err}");
    }

    #[tokio::test]
    async fn an_over_quota_refusal_carries_the_relayers_explanation() {
        let mut relayer = mockito::Server::new_async().await;
        let explanation =
            "this Commit needs 64.00 GiB, but only 36.00 GiB of your 100.00 GiB quota is left";
        relayer
            .mock("POST", "/v1/commits")
            .with_status(403)
            .with_body(json!({ "error": "quota_exceeded", "message": explanation }).to_string())
            .create_async()
            .await;

        let client = RelayerClient::new(&relayer.url(), TOKEN.to_string());
        let err = client.submit_commit(&drive(), &packs()).await.unwrap_err();

        assert!(matches!(err, RelayerError::QuotaExceeded(_)), "{err:?}");
        assert!(err.to_string().contains(explanation), "{err}");
    }

    #[tokio::test]
    async fn a_failed_submission_reports_the_status_and_message() {
        let mut relayer = mockito::Server::new_async().await;
        relayer
            .mock("POST", "/v1/commits")
            .with_status(502)
            .with_body(
                json!({ "error": "submission_failed", "message": "0G did not accept the Commit: insufficient funds" })
                    .to_string(),
            )
            .create_async()
            .await;

        let client = RelayerClient::new(&relayer.url(), TOKEN.to_string());
        let err = client.submit_commit(&drive(), &packs()).await.unwrap_err();

        let text = err.to_string();
        assert!(
            text.contains("502") && text.contains("insufficient funds"),
            "{text}"
        );
    }
}
