//! Shared Workspaces at the Coordinator (SPEC §4.2, ADR-0016).
//!
//! A shared Workspace is a Clerk Organization. The Client makes one in two calls:
//! [`CoordinatorClient::create_shared_workspace`] makes the Organization and learns its ID,
//! which the Workspace Key's seal names, and [`CoordinatorClient::set_up_shared_workspace`]
//! keeps the Workspace Key sealed to the Admin's own public key. An Admin adds a Member by
//! the email of their slashfs account: [`CoordinatorClient::find_account`] gives the
//! account's public key, and [`CoordinatorClient::add_member`] keeps the Workspace Key
//! sealed to it and makes the account a Member.
//!
//! Once a Member is removed, a remaining Member's app makes the Workspace Key's next
//! generation and keeps it with [`CoordinatorClient::add_workspace_generation`] (ADR-0017).

use reqwest::Method;
use serde::{Deserialize, Serialize};

use super::{
    CoordinatorClient, CoordinatorError, DRIVE_TIMEOUT, NewWorkspaceGeneration, WorkspaceBody,
    WorkspaceRecord, fixed, hex_bytes,
};

/// An account an Admin can add to a Workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundAccount {
    /// Its Clerk user ID.
    pub user_id: String,
    /// The X25519 public key the Workspace Key is sealed to for it.
    pub public_key: [u8; 32],
}

impl CoordinatorClient {
    /// Makes a shared Workspace called `name`, a Clerk Organization whose first Admin is the
    /// user, and returns its ID. It isn't listed until
    /// [`set_up_shared_workspace`](Self::set_up_shared_workspace) keeps its key.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::WorkspacesOff`] while Clerk lets the user make none, or
    /// another [`CoordinatorError`] if the call fails.
    pub async fn create_shared_workspace(&self, name: &str) -> Result<String, CoordinatorError> {
        let made: MadeWorkspace = self
            .call(
                Method::POST,
                "/v1/workspaces",
                Some(&NewSharedWorkspace { name }),
                DRIVE_TIMEOUT,
            )
            .await?;
        Ok(made.workspace_id)
    }

    /// Sets up the shared Workspace `workspace_id`, which the user is an Admin of, at the
    /// first Drive Key Generation, with its Workspace Key sealed to the user's own public
    /// key. The same key again changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::WorkspaceExists`] if it was set up with another key,
    /// [`CoordinatorError::NotAdmin`] if the user isn't one of its Admins, or another
    /// [`CoordinatorError`] if the call fails.
    pub async fn set_up_shared_workspace(
        &self,
        workspace_id: &str,
        sealed_key: &[u8],
    ) -> Result<WorkspaceRecord, CoordinatorError> {
        let body = SealedKeyBody {
            sealed_key: hex_bytes(sealed_key),
        };
        let path = format!("/v1/workspaces/{workspace_id}");
        let set_up: WorkspaceBody = self
            .call(Method::PUT, &path, Some(&body), DRIVE_TIMEOUT)
            .await?;
        set_up.parse()
    }

    /// The slashfs account whose email address is `email`, with its public key, for an
    /// Admin of the shared Workspace `workspace_id` to add.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::AccountNotFound`] if no account has this email,
    /// [`CoordinatorError::AccountNotSetUp`] if it has never set slashfs up,
    /// [`CoordinatorError::NotAdmin`] if the user isn't one of the Workspace's Admins, or
    /// another [`CoordinatorError`] if the call fails or its answer is malformed.
    pub async fn find_account(
        &self,
        workspace_id: &str,
        email: &str,
    ) -> Result<FoundAccount, CoordinatorError> {
        let path = format!("/v1/workspaces/{workspace_id}/members/lookup");
        let found: FoundBody = self
            .call(
                Method::POST,
                &path,
                Some(&EmailBody { email }),
                DRIVE_TIMEOUT,
            )
            .await?;
        Ok(FoundAccount {
            public_key: fixed(&found.public_key, "a public key")?,
            user_id: found.user_id,
        })
    }

    /// Makes `user_id` a Member of the shared Workspace `workspace_id`, with the Workspace
    /// Key sealed to their public key at `generation`.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::OldGeneration`] if the Workspace is at another
    /// generation, [`CoordinatorError::NotAdmin`] if the user isn't one of its Admins, or
    /// another [`CoordinatorError`] if the call fails.
    pub async fn add_member(
        &self,
        workspace_id: &str,
        user_id: &str,
        generation: u32,
        sealed_key: &[u8],
    ) -> Result<(), CoordinatorError> {
        let body = MemberBody {
            generation,
            sealed_key: hex_bytes(sealed_key),
        };
        let path = format!("/v1/workspaces/{workspace_id}/members/{user_id}");
        self.send(Method::PUT, &path, Some(&body), DRIVE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Keeps the next generation of the shared Workspace `workspace_id`'s Workspace Key, if
    /// the Workspace still needs it and is at the generation before (ADR-0017), and returns
    /// the Workspace as the user sees it then.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::OldGeneration`] if another app made it first or the
    /// Workspace needs none, [`CoordinatorError::MembersChanged`] if it isn't sealed to
    /// exactly the Workspace's Members, or another [`CoordinatorError`] if the call fails.
    pub async fn add_workspace_generation(
        &self,
        workspace_id: &str,
        next: &NewWorkspaceGeneration,
    ) -> Result<WorkspaceRecord, CoordinatorError> {
        let body = NewWorkspaceGenerationBody {
            generation: next.generation,
            previous_key: hex_bytes(&next.previous_key),
            members: next
                .members
                .iter()
                .map(|m| SealedForMemberBody {
                    user_id: &m.user_id,
                    sealed_key: hex_bytes(&m.sealed_key),
                })
                .collect(),
        };
        let path = format!("/v1/workspaces/{workspace_id}/generations");
        let made: WorkspaceBody = self
            .call(Method::POST, &path, Some(&body), DRIVE_TIMEOUT)
            .await?;
        made.parse()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NewWorkspaceGenerationBody<'a> {
    generation: u32,
    previous_key: String,
    members: Vec<SealedForMemberBody<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SealedForMemberBody<'a> {
    user_id: &'a str,
    sealed_key: String,
}

#[derive(Serialize)]
struct NewSharedWorkspace<'a> {
    name: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MadeWorkspace {
    workspace_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SealedKeyBody {
    sealed_key: String,
}

#[derive(Serialize)]
struct EmailBody<'a> {
    email: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FoundBody {
    user_id: String,
    public_key: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MemberBody {
    generation: u32,
    sealed_key: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Matcher;
    use serde_json::json;

    const TOKEN: &str = "test-access-token";

    fn client(server: &mockito::Server) -> CoordinatorClient {
        CoordinatorClient::new(&server.url(), TOKEN.to_string())
    }

    #[tokio::test]
    async fn listing_reads_a_shared_workspace_with_its_name_role_and_sealed_key() {
        let mut coordinator = mockito::Server::new_async().await;
        coordinator
            .mock("GET", "/v1/workspaces")
            .with_body(
                json!({ "userId": "user_bob", "canCreateWorkspaces": true, "workspaces": [
                    { "workspaceId": "user_bob", "personal": true, "name": null,
                      "admin": true, "generation": 1, "wrappedKey": "0xaa" },
                    { "workspaceId": "org_acme", "personal": false, "name": "Acme",
                      "admin": false, "generation": 2, "sealedKey": "0xbb" },
                    { "workspaceId": "org_new", "personal": false, "name": "New",
                      "admin": false, "generation": 1, "sealedKey": null },
                ] })
                .to_string(),
            )
            .create_async()
            .await;

        let listed = client(&coordinator).list_workspaces().await.unwrap();

        assert!(listed.can_create_workspaces);
        assert_eq!(
            listed.workspaces[1],
            WorkspaceRecord {
                workspace_id: "org_acme".into(),
                personal: false,
                name: Some("Acme".into()),
                admin: false,
                generation: 2,
                key: Some(vec![0xbb]),
                previous_keys: Vec::new(),
                needs_generation: false,
                members: Vec::new(),
            }
        );
        assert_eq!(listed.workspaces[2].key, None);
    }

    #[tokio::test]
    async fn a_workspace_that_needs_a_new_generation_lists_the_members_to_seal_it_to_and_keeps_it()
    {
        let mut coordinator = mockito::Server::new_async().await;
        let listed = coordinator
            .mock("GET", "/v1/workspaces")
            .with_body(
                json!({ "userId": "user_alice", "workspaces": [
                    { "workspaceId": "org_acme", "personal": false, "name": "Acme",
                      "admin": true, "generation": 2, "sealedKey": "0xbb",
                      "previousKeys": ["0x01"], "needsGeneration": true,
                      "members": [{ "userId": "user_alice",
                                    "publicKey": format!("0x{}", "07".repeat(32)) }] },
                ] })
                .to_string(),
            )
            .create_async()
            .await;
        let made = coordinator
            .mock("POST", "/v1/workspaces/org_acme/generations")
            .match_body(Matcher::Json(json!({
                "generation": 3, "previousKey": "0x02",
                "members": [{ "userId": "user_alice", "sealedKey": "0xcc" }],
            })))
            .with_body(
                json!({ "workspaceId": "org_acme", "personal": false, "name": "Acme",
                        "admin": true, "generation": 3, "sealedKey": "0xcc",
                        "previousKeys": ["0x01", "0x02"], "needsGeneration": false })
                .to_string(),
            )
            .create_async()
            .await;
        let client = client(&coordinator);

        let workspace = client.list_workspaces().await.unwrap().workspaces.remove(0);
        let next = NewWorkspaceGeneration {
            generation: 3,
            previous_key: vec![2],
            members: vec![crate::coordinator::SealedForMember {
                user_id: "user_alice".into(),
                sealed_key: vec![0xcc],
            }],
        };
        let kept = client
            .add_workspace_generation("org_acme", &next)
            .await
            .unwrap();

        listed.assert_async().await;
        made.assert_async().await;
        assert!(workspace.needs_generation);
        assert_eq!(workspace.previous_keys, vec![vec![1]]);
        assert_eq!(
            workspace.members,
            vec![crate::coordinator::WorkspaceMember {
                user_id: "user_alice".into(),
                public_key: [7; 32],
            }]
        );
        assert_eq!(kept.generation, 3);
        assert_eq!(kept.previous_keys, vec![vec![1], vec![2]]);
        assert!(!kept.needs_generation && kept.members.is_empty());
    }

    #[tokio::test]
    async fn making_a_shared_workspace_sends_its_name_then_its_sealed_key() {
        let mut coordinator = mockito::Server::new_async().await;
        let made = coordinator
            .mock("POST", "/v1/workspaces")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .match_body(Matcher::Json(json!({ "name": "Acme" })))
            .with_status(201)
            .with_body(json!({ "workspaceId": "org_acme", "name": "Acme" }).to_string())
            .create_async()
            .await;
        let set_up = coordinator
            .mock("PUT", "/v1/workspaces/org_acme")
            .match_body(Matcher::Json(json!({ "sealedKey": "0x0102" })))
            .with_status(201)
            .with_body(
                json!({ "workspaceId": "org_acme", "personal": false, "name": "Acme",
                        "admin": true, "generation": 1, "sealedKey": "0x0102" })
                .to_string(),
            )
            .create_async()
            .await;
        let client = client(&coordinator);

        let id = client.create_shared_workspace("Acme").await.unwrap();
        let workspace = client.set_up_shared_workspace(&id, &[1, 2]).await.unwrap();

        made.assert_async().await;
        set_up.assert_async().await;
        assert_eq!(id, "org_acme");
        assert!(workspace.admin);
        assert_eq!(workspace.key, Some(vec![1, 2]));
    }

    #[tokio::test]
    async fn adding_a_member_finds_their_public_key_then_sends_the_key_sealed_to_it() {
        let mut coordinator = mockito::Server::new_async().await;
        let found = coordinator
            .mock("POST", "/v1/workspaces/org_acme/members/lookup")
            .match_body(Matcher::Json(json!({ "email": "bob@example.com" })))
            .with_body(
                json!({ "userId": "user_bob", "publicKey": format!("0x{}", "07".repeat(32)) })
                    .to_string(),
            )
            .create_async()
            .await;
        let added = coordinator
            .mock("PUT", "/v1/workspaces/org_acme/members/user_bob")
            .match_body(Matcher::Json(
                json!({ "generation": 3, "sealedKey": "0xff" }),
            ))
            .with_status(204)
            .create_async()
            .await;
        let client = client(&coordinator);

        let account = client
            .find_account("org_acme", "bob@example.com")
            .await
            .unwrap();
        client
            .add_member("org_acme", &account.user_id, 3, &[0xff])
            .await
            .unwrap();

        found.assert_async().await;
        added.assert_async().await;
        assert_eq!(account.public_key, [7; 32]);
    }

    #[tokio::test]
    async fn each_refusal_about_workspaces_and_members_is_its_own_error() {
        let mut coordinator = mockito::Server::new_async().await;
        for (path, status, code) in [
            ("/v1/workspaces/org_a/members/lookup", 403, "not_admin"),
            (
                "/v1/workspaces/org_b/members/lookup",
                404,
                "workspace_not_found",
            ),
            (
                "/v1/workspaces/org_c/members/lookup",
                404,
                "account_not_found",
            ),
            (
                "/v1/workspaces/org_d/members/lookup",
                409,
                "account_not_set_up",
            ),
        ] {
            coordinator
                .mock("POST", path)
                .with_status(status)
                .with_body(json!({ "error": code, "message": code }).to_string())
                .create_async()
                .await;
        }
        coordinator
            .mock("POST", "/v1/workspaces")
            .with_status(403)
            .with_body(json!({ "error": "workspaces_off", "message": "off" }).to_string())
            .create_async()
            .await;
        coordinator
            .mock("POST", "/v1/workspaces/org_e/generations")
            .with_status(409)
            .with_body(json!({ "error": "members_changed", "message": "changed" }).to_string())
            .create_async()
            .await;
        let client = client(&coordinator);
        let next = NewWorkspaceGeneration {
            generation: 2,
            previous_key: vec![1],
            members: Vec::new(),
        };

        let errors = [
            client.find_account("org_a", "x@y.z").await.unwrap_err(),
            client.find_account("org_b", "x@y.z").await.unwrap_err(),
            client.find_account("org_c", "x@y.z").await.unwrap_err(),
            client.find_account("org_d", "x@y.z").await.unwrap_err(),
            client.create_shared_workspace("Acme").await.unwrap_err(),
            client
                .add_workspace_generation("org_e", &next)
                .await
                .unwrap_err(),
        ];

        assert!(matches!(errors[0], CoordinatorError::NotAdmin(_)));
        assert!(matches!(errors[1], CoordinatorError::WorkspaceNotFound(_)));
        assert!(matches!(errors[2], CoordinatorError::AccountNotFound(_)));
        assert!(matches!(errors[3], CoordinatorError::AccountNotSetUp(_)));
        assert!(matches!(errors[4], CoordinatorError::WorkspacesOff(_)));
        assert!(matches!(errors[5], CoordinatorError::MembersChanged(_)));
    }
}
