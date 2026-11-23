//! The user's Drives through a `mockito` Coordinator, signed in with a session from the
//! in-memory secret store and refreshed by a `mockito` Clerk.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use slashfs_client::drives::{self, CoordinatorDirectory, DriveDirectory};
use slashfs_client::keys::MasterKeys;
use slashfs_client::network::Services;
use slashfs_client::sign_in::{ClerkApp, Session};
use slashfs_client::testing::MemorySecrets;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn services(coordinator: &mockito::Server, clerk: &mockito::Server) -> Services {
    Services {
        coordinator_url: coordinator.url(),
        clerk: ClerkApp {
            issuer: clerk.url(),
            client_id: "slashfs-cli".to_string(),
        },
    }
}

/// A secret store signed in to `app` with an access token that expires in `expires_in`
/// seconds.
fn signed_in(app: &ClerkApp, access_token: &str, expires_in: u64) -> Arc<MemorySecrets> {
    let secrets = Arc::new(MemorySecrets::default());
    let session = Session {
        access_token: access_token.to_string(),
        refresh_token: Some("rt-old".to_string()),
        expires_at: now() + expires_in,
        account: None,
    };
    secrets.sign_in(app, &session);
    secrets
}

#[test]
fn init_through_the_coordinator_signs_every_call_with_the_stored_session() {
    let (mut coordinator, clerk) = (mockito::Server::new(), mockito::Server::new());
    let services = services(&coordinator, &clerk);
    let secrets = signed_in(&services.clerk, "at-fresh", 3600);
    let listed = coordinator
        .mock("GET", "/v1/drives")
        .match_header("authorization", "Bearer at-fresh")
        .with_body(r#"{"userId":"user_alice","drives":[]}"#)
        .create();
    // The Coordinator answers with the Drive it made, as it was sent.
    let created = coordinator
        .mock("POST", "/v1/drives")
        .match_header("authorization", "Bearer at-fresh")
        .with_body_from_request(|request| request.body().unwrap().clone())
        .create();
    let directory = CoordinatorDirectory::connect(&services, secrets.clone()).unwrap();
    let keys = MasterKeys::for_app(&services.clerk, secrets);

    let made = drives::init(&directory, &keys, "Drive").unwrap();

    listed.assert();
    created.assert();
    assert!(made.recovery_phrase.is_some());
    assert!(keys.load("user_alice").unwrap().is_some());
}

#[test]
fn an_expiring_session_is_refreshed_before_the_coordinator_is_called() {
    let (mut coordinator, mut clerk) = (mockito::Server::new(), mockito::Server::new());
    let services = services(&coordinator, &clerk);
    let secrets = signed_in(&services.clerk, "at-old", 30);
    let refreshed = clerk
        .mock("POST", "/oauth/token")
        .with_body(r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":86400}"#)
        .create();
    let listed = coordinator
        .mock("GET", "/v1/drives")
        .match_header("authorization", "Bearer at-new")
        .with_body(r#"{"userId":"user_alice","drives":[]}"#)
        .create();
    let directory = CoordinatorDirectory::connect(&services, secrets).unwrap();

    let listing = directory.list().unwrap();

    refreshed.assert();
    listed.assert();
    assert_eq!(listing.user_id, "user_alice");
}

#[test]
fn connecting_without_a_session_says_to_log_in_and_calls_no_coordinator() {
    let (mut coordinator, clerk) = (mockito::Server::new(), mockito::Server::new());
    let any_call = coordinator
        .mock("GET", mockito::Matcher::Any)
        .expect(0)
        .create();

    let err = CoordinatorDirectory::connect(
        &services(&coordinator, &clerk),
        Arc::new(MemorySecrets::default()),
    )
    .unwrap_err();

    any_call.assert();
    assert!(format!("{err:#}").contains("slashfs login"), "{err:#}");
}
