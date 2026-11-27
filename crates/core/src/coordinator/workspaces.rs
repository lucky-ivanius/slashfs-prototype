//! Shared Workspaces at the Coordinator (SPEC §4.2, ADR-0016).
//!
//! A shared Workspace is a Clerk Organization. The Client makes one in two calls:
//! [`CoordinatorClient::create_shared_workspace`] makes the Organization and learns its ID,
//! which the Workspace Key's seal names, and [`CoordinatorClient::set_up_shared_workspace`]
//! keeps the Workspace Key sealed to the Admin's own public key.
//!
//! Members join by invitation (ADR-0022). An Admin invites an email address with
//! [`CoordinatorClient::invite`], which answers the same whether or not an account has it.
//! The invited account reads its [`CoordinatorClient::invitations`], and accepts or declines
//! each. Once it accepts, an Admin's app sees it among the Workspace's
//! [`new_members`](WorkspaceRecord::new_members) and keeps the Workspace Key sealed to it
//! with [`CoordinatorClient::seal_for_member`].
//!
//! Once a Member is removed, a remaining Member's app makes the Workspace Key's next
//! generation and keeps it with [`CoordinatorClient::add_workspace_generation`] (ADR-0017).

use reqwest::Method;
use serde::{Deserialize, Serialize};

use super::{
    CoordinatorClient, CoordinatorError, DRIVE_TIMEOUT, NewWorkspaceGeneration, WorkspaceBody,
    WorkspaceRecord, hex_bytes,
};

/// An invitation to a shared Workspace, as the invited account sees it. Nothing else of the
/// Workspace shows before it accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitation {
    /// The Workspace's ID: its Clerk Organization's.
    pub workspace_id: String,
    /// The Workspace's name when the invitation was sent.
    pub name: String,
    /// The Clerk user ID of the Admin who sent it.
    pub invited_by: String,
    /// The Admin's name, or their email address when Clerk has no name for them.
    pub invited_by_name: Option<String>,
    /// When it was sent, in milliseconds since the Unix epoch.
    pub invited_at_ms: u64,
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

    /// Invites `email` to the shared Workspace `workspace_id`, which the user is an Admin
    /// of. The Coordinator answers the same whether or not an account has `email`.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::NotAdmin`] if the user isn't one of its Admins,
    /// [`CoordinatorError::TooManyInvitations`] if the address has too many waiting, or
    /// another [`CoordinatorError`] if the call fails.
    pub async fn invite(&self, workspace_id: &str, email: &str) -> Result<(), CoordinatorError> {
        let path = format!("/v1/workspaces/{workspace_id}/invitations");
        self.send(
            Method::POST,
            &path,
            Some(&EmailBody { email }),
            DRIVE_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    /// The invitations sent to the user's verified email addresses, to Workspaces they
    /// aren't a Member of.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the call fails or its answer is malformed.
    pub async fn invitations(&self) -> Result<Vec<Invitation>, CoordinatorError> {
        let listed: InvitationList = self
            .call::<(), _>(Method::GET, "/v1/invitations", None, DRIVE_TIMEOUT)
            .await?;
        Ok(listed
            .invitations
            .into_iter()
            .map(|i| Invitation {
                workspace_id: i.workspace_id,
                name: i.name,
                invited_by: i.invited_by.user_id,
                invited_by_name: i.invited_by.name,
                invited_at_ms: i.invited_at,
            })
            .collect())
    }

    /// Accepts the user's invitation to the shared Workspace `workspace_id`: they become a
    /// Member, and wait for an Admin's app to seal the Workspace Key to them.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::InvitationNotFound`] if there is no such invitation,
    /// [`CoordinatorError::AccountNotSetUp`] if the account has no public key yet, or
    /// another [`CoordinatorError`] if the call fails.
    pub async fn accept_invitation(&self, workspace_id: &str) -> Result<(), CoordinatorError> {
        let path = format!("/v1/invitations/{workspace_id}/accept");
        self.send::<()>(Method::POST, &path, None, DRIVE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Declines the user's invitation to the shared Workspace `workspace_id`, which is then
    /// forgotten. Declining one that isn't there changes nothing.
    ///
    /// # Errors
    ///
    /// Returns a [`CoordinatorError`] if the call fails.
    pub async fn decline_invitation(&self, workspace_id: &str) -> Result<(), CoordinatorError> {
        let path = format!("/v1/invitations/{workspace_id}");
        self.send::<()>(Method::DELETE, &path, None, DRIVE_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Keeps the shared Workspace `workspace_id`'s Workspace Key sealed to `user_id`, a
    /// Member who joined, at `generation`. If an Admin's app sealed it to them first, that
    /// one stays.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorError::OldGeneration`] if the Workspace is at another
    /// generation, [`CoordinatorError::MemberNotFound`] if Clerk doesn't count `user_id` as
    /// a Member, [`CoordinatorError::NotAdmin`] if the user isn't one of its Admins, or
    /// another [`CoordinatorError`] if the call fails.
    pub async fn seal_for_member(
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
        let path = format!("/v1/workspaces/{workspace_id}/members/{user_id}/key");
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
struct InvitationList {
    invitations: Vec<InvitationBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InvitationBody {
    workspace_id: String,
    name: String,
    invited_by: InviterBody,
    invited_at: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InviterBody {
    user_id: String,
    #[serde(default)]
    name: Option<String>,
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
                new_members: Vec::new(),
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
    async fn an_admin_invites_an_email_and_seals_the_key_to_a_member_who_joined() {
        let mut coordinator = mockito::Server::new_async().await;
        let invited = coordinator
            .mock("POST", "/v1/workspaces/org_acme/invitations")
            .match_body(Matcher::Json(json!({ "email": "bob@example.com" })))
            .with_status(204)
            .create_async()
            .await;
        let listed = coordinator
            .mock("GET", "/v1/workspaces")
            .with_body(
                json!({ "userId": "user_alice", "workspaces": [
                    { "workspaceId": "org_acme", "personal": false, "name": "Acme",
                      "admin": true, "generation": 3, "sealedKey": "0xbb",
                      "newMembers": [{ "userId": "user_bob",
                                       "publicKey": format!("0x{}", "07".repeat(32)) }] },
                ] })
                .to_string(),
            )
            .create_async()
            .await;
        let sealed = coordinator
            .mock("PUT", "/v1/workspaces/org_acme/members/user_bob/key")
            .match_body(Matcher::Json(
                json!({ "generation": 3, "sealedKey": "0xff" }),
            ))
            .with_status(204)
            .create_async()
            .await;
        let client = client(&coordinator);

        client.invite("org_acme", "bob@example.com").await.unwrap();
        let workspace = client.list_workspaces().await.unwrap().workspaces.remove(0);
        client
            .seal_for_member("org_acme", "user_bob", 3, &[0xff])
            .await
            .unwrap();

        invited.assert_async().await;
        listed.assert_async().await;
        sealed.assert_async().await;
        assert_eq!(
            workspace.new_members,
            vec![crate::coordinator::WorkspaceMember {
                user_id: "user_bob".into(),
                public_key: [7; 32],
            }]
        );
    }

    #[tokio::test]
    async fn an_invited_account_reads_its_invitations_and_accepts_or_declines_them() {
        let mut coordinator = mockito::Server::new_async().await;
        let listed = coordinator
            .mock("GET", "/v1/invitations")
            .match_header("authorization", format!("Bearer {TOKEN}").as_str())
            .with_body(
                json!({ "invitations": [
                    { "workspaceId": "org_acme", "name": "Acme",
                      "invitedBy": { "userId": "user_alice", "name": "Alice Admin" },
                      "invitedAt": 1_700_000_000_000_u64 },
                    { "workspaceId": "org_beta", "name": "Beta",
                      "invitedBy": { "userId": "user_carol", "name": null },
                      "invitedAt": 1_700_000_000_001_u64 },
                ] })
                .to_string(),
            )
            .create_async()
            .await;
        let accepted = coordinator
            .mock("POST", "/v1/invitations/org_acme/accept")
            .with_status(204)
            .create_async()
            .await;
        let declined = coordinator
            .mock("DELETE", "/v1/invitations/org_beta")
            .with_status(204)
            .create_async()
            .await;
        let client = client(&coordinator);

        let invitations = client.invitations().await.unwrap();
        client.accept_invitation("org_acme").await.unwrap();
        client.decline_invitation("org_beta").await.unwrap();

        listed.assert_async().await;
        accepted.assert_async().await;
        declined.assert_async().await;
        assert_eq!(
            invitations,
            vec![
                Invitation {
                    workspace_id: "org_acme".into(),
                    name: "Acme".into(),
                    invited_by: "user_alice".into(),
                    invited_by_name: Some("Alice Admin".into()),
                    invited_at_ms: 1_700_000_000_000,
                },
                Invitation {
                    workspace_id: "org_beta".into(),
                    name: "Beta".into(),
                    invited_by: "user_carol".into(),
                    invited_by_name: None,
                    invited_at_ms: 1_700_000_000_001,
                },
            ]
        );
    }

    #[tokio::test]
    async fn each_refusal_about_workspaces_and_members_is_its_own_error() {
        let mut coordinator = mockito::Server::new_async().await;
        for (method, path, status, code) in [
            ("POST", "/v1/workspaces/org_a/invitations", 403, "not_admin"),
            (
                "POST",
                "/v1/workspaces/org_b/invitations",
                404,
                "workspace_not_found",
            ),
            (
                "POST",
                "/v1/workspaces/org_c/invitations",
                409,
                "too_many_invitations",
            ),
            (
                "POST",
                "/v1/invitations/org_d/accept",
                404,
                "invitation_not_found",
            ),
            (
                "POST",
                "/v1/invitations/org_e/accept",
                409,
                "account_not_set_up",
            ),
            (
                "PUT",
                "/v1/workspaces/org_f/members/user_x/key",
                404,
                "member_not_found",
            ),
            ("POST", "/v1/workspaces", 403, "workspaces_off"),
            (
                "POST",
                "/v1/workspaces/org_g/generations",
                409,
                "members_changed",
            ),
        ] {
            coordinator
                .mock(method, path)
                .with_status(status)
                .with_body(json!({ "error": code, "message": code }).to_string())
                .create_async()
                .await;
        }
        let client = client(&coordinator);
        let next = NewWorkspaceGeneration {
            generation: 2,
            previous_key: vec![1],
            members: Vec::new(),
        };

        let errors = [
            client.invite("org_a", "x@y.z").await.unwrap_err(),
            client.invite("org_b", "x@y.z").await.unwrap_err(),
            client.invite("org_c", "x@y.z").await.unwrap_err(),
            client.accept_invitation("org_d").await.unwrap_err(),
            client.accept_invitation("org_e").await.unwrap_err(),
            client
                .seal_for_member("org_f", "user_x", 1, &[1])
                .await
                .unwrap_err(),
            client.create_shared_workspace("Acme").await.unwrap_err(),
            client
                .add_workspace_generation("org_g", &next)
                .await
                .unwrap_err(),
        ];

        assert!(matches!(errors[0], CoordinatorError::NotAdmin(_)));
        assert!(matches!(errors[1], CoordinatorError::WorkspaceNotFound(_)));
        assert!(matches!(errors[2], CoordinatorError::TooManyInvitations(_)));
        assert!(matches!(errors[3], CoordinatorError::InvitationNotFound(_)));
        assert!(matches!(errors[4], CoordinatorError::AccountNotSetUp(_)));
        assert!(matches!(errors[5], CoordinatorError::MemberNotFound(_)));
        assert!(matches!(errors[6], CoordinatorError::WorkspacesOff(_)));
        assert!(matches!(errors[7], CoordinatorError::MembersChanged(_)));
    }
}
