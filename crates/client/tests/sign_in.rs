//! Signing in with Clerk and refreshing the access token, against a `mockito` Clerk and an
//! in-memory secret store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mockito::Matcher;
use sha2::{Digest, Sha256};
use slashfs_client::sign_in::{self, ClerkApp, Session};
use slashfs_client::testing::MemorySecrets;
use slashfs_client::{SecretKind, SecretStore};

fn app(clerk: &mockito::Server) -> ClerkApp {
    ClerkApp {
        issuer: clerk.url(),
        client_id: "slashfs-cli".to_string(),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// The one session `secrets` keeps.
fn stored_session(secrets: &MemorySecrets) -> Option<Session> {
    let bytes = secrets.only(SecretKind::Session)?;
    Some(serde_json::from_slice(&bytes).unwrap())
}

fn store_session(secrets: &MemorySecrets, app: &ClerkApp, session: &Session) {
    let bytes = serde_json::to_vec(session).unwrap();
    secrets
        .save(SecretKind::Session, &app.session_key(), &bytes)
        .unwrap();
}

/// A browser that signs the user in: it follows the sign-in URL straight to the redirect,
/// sending back `query` (with `{state}` replaced by the request's state). It records what
/// it was asked to open.
fn browser(
    query: &'static str,
    opened: Arc<Mutex<Option<url::Url>>>,
) -> impl FnOnce(&str) -> anyhow::Result<()> {
    move |sign_in_url: &str| {
        let url = url::Url::parse(sign_in_url).unwrap();
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        *opened.lock().unwrap() = Some(url);
        let target = format!(
            "{}?{}",
            params["redirect_uri"],
            query.replace("{state}", &params["state"])
        );
        std::thread::spawn(move || reqwest::blocking::get(target).unwrap().text().unwrap());
        Ok(())
    }
}

fn query_param(url: &url::Url, name: &str) -> String {
    url.query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

#[test]
fn login_exchanges_the_code_with_its_pkce_verifier_and_stores_the_session() {
    let mut clerk = mockito::Server::new();
    let verifier = Arc::new(Mutex::new(String::new()));
    let seen = Arc::clone(&verifier);
    let token = clerk
        .mock("POST", "/oauth/token")
        .match_body(Matcher::AllOf(vec![
            Matcher::UrlEncoded("grant_type".into(), "authorization_code".into()),
            Matcher::UrlEncoded("code".into(), "the-code".into()),
            Matcher::UrlEncoded("client_id".into(), "slashfs-cli".into()),
        ]))
        .with_body_from_request(move |request| {
            let form: HashMap<String, String> =
                url::form_urlencoded::parse(request.body().unwrap())
                    .into_owned()
                    .collect();
            *seen.lock().unwrap() = form["code_verifier"].clone();
            br#"{"access_token":"at-1","refresh_token":"rt-1","expires_in":86400,"token_type":"bearer"}"#.to_vec()
        })
        .create();
    let secrets = MemorySecrets::default();
    let opened = Arc::new(Mutex::new(None));

    sign_in::login(
        &app(&clerk),
        &secrets,
        browser("code=the-code&state={state}", Arc::clone(&opened)),
    )
    .unwrap();

    token.assert();
    let opened = opened.lock().unwrap().clone().unwrap();
    assert_eq!(opened.path(), "/oauth/authorize");
    assert_eq!(query_param(&opened, "client_id"), "slashfs-cli");
    assert_eq!(query_param(&opened, "code_challenge_method"), "S256");
    // The verifier sent to Clerk is the one the challenge was made from.
    assert_eq!(
        query_param(&opened, "code_challenge"),
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.lock().unwrap().as_bytes()))
    );
    let session = stored_session(&secrets).unwrap();
    assert_eq!(session.access_token, "at-1");
    assert_eq!(session.refresh_token.as_deref(), Some("rt-1"));
    assert!(session.expires_at >= now() + 86_000);
}

#[test]
fn login_refuses_a_redirect_with_another_state_and_stores_nothing() {
    let mut clerk = mockito::Server::new();
    let token = clerk.mock("POST", "/oauth/token").expect(0).create();
    let secrets = MemorySecrets::default();

    let err = sign_in::login(
        &app(&clerk),
        &secrets,
        browser("code=the-code&state=forged", Arc::default()),
    )
    .unwrap_err();

    token.assert();
    assert!(err.to_string().contains("does not belong"), "{err}");
    assert_eq!(stored_session(&secrets), None);
}

#[test]
fn login_reports_a_declined_sign_in() {
    let clerk = mockito::Server::new();
    let secrets = MemorySecrets::default();

    let err = sign_in::login(
        &app(&clerk),
        &secrets,
        browser(
            "error=access_denied&error_description=The+user+denied+access&state={state}",
            Arc::default(),
        ),
    )
    .unwrap_err();

    assert!(err.to_string().contains("The user denied access"), "{err}");
    assert_eq!(stored_session(&secrets), None);
}

#[test]
fn with_no_session_the_user_is_told_to_log_in() {
    let clerk = mockito::Server::new();

    let err = sign_in::access_token(&app(&clerk), &MemorySecrets::default()).unwrap_err();

    assert!(err.to_string().contains("slashfs login"), "{err}");
}

#[test]
fn a_fresh_access_token_is_used_as_is() {
    let mut clerk = mockito::Server::new();
    let token = clerk.mock("POST", "/oauth/token").expect(0).create();
    let app = app(&clerk);
    let secrets = MemorySecrets::default();
    let session = Session {
        access_token: "at-fresh".into(),
        refresh_token: Some("rt".into()),
        expires_at: now() + 3600,
    };
    store_session(&secrets, &app, &session);

    assert_eq!(sign_in::access_token(&app, &secrets).unwrap(), "at-fresh");
    token.assert();
}

#[test]
fn an_expiring_access_token_is_refreshed_and_the_new_session_stored() {
    let mut clerk = mockito::Server::new();
    let token = clerk
        .mock("POST", "/oauth/token")
        .match_body(Matcher::AllOf(vec![
            Matcher::UrlEncoded("grant_type".into(), "refresh_token".into()),
            Matcher::UrlEncoded("refresh_token".into(), "rt-old".into()),
            Matcher::UrlEncoded("client_id".into(), "slashfs-cli".into()),
        ]))
        .with_body(r#"{"access_token":"at-new","refresh_token":"rt-new","expires_in":86400}"#)
        .create();
    let app = app(&clerk);
    let secrets = MemorySecrets::default();
    let expiring = Session {
        access_token: "at-old".into(),
        refresh_token: Some("rt-old".into()),
        expires_at: now() + 30,
    };
    store_session(&secrets, &app, &expiring);

    assert_eq!(sign_in::access_token(&app, &secrets).unwrap(), "at-new");

    token.assert();
    let stored = stored_session(&secrets).unwrap();
    assert_eq!(stored.access_token, "at-new");
    assert_eq!(stored.refresh_token.as_deref(), Some("rt-new"));
}

#[test]
fn a_revoked_refresh_token_tells_the_user_to_log_in_again() {
    let mut clerk = mockito::Server::new();
    clerk
        .mock("POST", "/oauth/token")
        .with_status(400)
        .with_body(r#"{"error":"invalid_grant","error_description":"refresh token revoked"}"#)
        .create();
    let app = app(&clerk);
    let secrets = MemorySecrets::default();
    let expired = Session {
        access_token: "at-old".into(),
        refresh_token: Some("rt-old".into()),
        expires_at: now() - 10,
    };
    store_session(&secrets, &app, &expired);

    let err = sign_in::access_token(&app, &secrets).unwrap_err();

    assert!(err.to_string().contains("slashfs login"), "{err}");
}

#[test]
fn a_session_is_kept_apart_for_each_clerk_app() {
    let clerk = mockito::Server::new();
    let galileo = app(&clerk);
    let other = ClerkApp {
        client_id: "another-client".to_string(),
        ..galileo.clone()
    };
    let secrets = MemorySecrets::default();
    let session = Session {
        access_token: "at-galileo".into(),
        refresh_token: None,
        expires_at: now() + 3600,
    };
    store_session(&secrets, &galileo, &session);

    let err = sign_in::access_token(&other, &secrets).unwrap_err();

    assert!(err.to_string().contains("slashfs login"), "{err}");
}
