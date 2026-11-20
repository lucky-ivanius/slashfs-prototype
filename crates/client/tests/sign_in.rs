//! Signing in with Clerk and refreshing the access token, against a `mockito` Clerk and an
//! in-memory secret store.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mockito::Matcher;
use sha2::{Digest, Sha256};
use slashfs_client::holder::kept_holder;
use slashfs_client::keys::MasterKeys;
use slashfs_client::sign_in::{self, Account, ClerkApp, Session, SignIn, SignInError};
use slashfs_client::testing::MemorySecrets;
use slashfs_client::{SecretKind, SecretStore};
use slashfs_core::crypto::MasterKey;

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
    let session = secrets.session(&app(&clerk)).unwrap();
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
    assert_eq!(secrets.session(&app(&clerk)), None);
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
    assert_eq!(secrets.session(&app(&clerk)), None);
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
        account: None,
    };
    secrets.sign_in(&app, &session);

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
        account: None,
    };
    secrets.sign_in(&app, &expiring);

    assert_eq!(sign_in::access_token(&app, &secrets).unwrap(), "at-new");

    token.assert();
    let stored = secrets.session(&app).unwrap();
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
        account: None,
    };
    secrets.sign_in(&app, &expired);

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
        account: None,
    };
    secrets.sign_in(&galileo, &session);

    let err = sign_in::access_token(&other, &secrets).unwrap_err();

    assert!(err.to_string().contains("slashfs login"), "{err}");
}

/// A store signed in to `app`, with a Master Key for `user_1` and a kept Writer Lease
/// holder ID for each of two Drives, as a Mac that has mounted them keeps.
fn signed_in_with_a_master_key_and_holders(app: &ClerkApp) -> (Arc<MemorySecrets>, MasterKey) {
    let secrets = Arc::new(MemorySecrets::default());
    secrets.sign_in(
        app,
        &Session {
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            expires_at: now() + 3600,
            account: None,
        },
    );
    let keys = MasterKeys::for_app(app, Arc::clone(&secrets) as Arc<dyn SecretStore>);
    let key = MasterKey::generate();
    keys.save("user_1", &key).unwrap();
    for drive_id in [[1u8; 32], [2u8; 32]] {
        kept_holder(secrets.as_ref(), &drive_id).unwrap();
    }
    (secrets, key)
}

/// The holder ID `secrets` keeps for Drive `drive_id`, read without making one.
fn kept_holder_id(secrets: &MemorySecrets, drive_id: &[u8; 32]) -> Option<Vec<u8>> {
    let account: String = drive_id.iter().map(|b| format!("{b:02x}")).collect();
    secrets.load(SecretKind::LeaseHolder, &account).unwrap()
}

#[test]
fn signing_out_deletes_the_session_and_the_holder_ids_and_keeps_the_master_key() {
    let clerk = mockito::Server::new();
    let app = app(&clerk);
    let (secrets, key) = signed_in_with_a_master_key_and_holders(&app);
    let holder = kept_holder(secrets.as_ref(), &[1u8; 32]).unwrap();

    sign_in::sign_out(&app, secrets.as_ref()).unwrap();

    assert_eq!(secrets.session(&app), None);
    for drive_id in [[1u8; 32], [2u8; 32]] {
        assert_eq!(kept_holder_id(&secrets, &drive_id), None);
    }
    assert_ne!(kept_holder(secrets.as_ref(), &[1u8; 32]).unwrap(), holder);
    let keys = MasterKeys::for_app(&app, Arc::clone(&secrets) as Arc<dyn SecretStore>);
    let kept = keys.load("user_1").unwrap().expect("the Master Key stays");
    assert_eq!(kept.to_bytes(), key.to_bytes());
}

#[test]
fn signing_out_when_signed_out_does_nothing() {
    let clerk = mockito::Server::new();

    sign_in::sign_out(&app(&clerk), &MemorySecrets::default()).unwrap();
}

#[test]
fn removing_this_device_signs_out_and_deletes_the_master_key_too() {
    let clerk = mockito::Server::new();
    let app = app(&clerk);
    let (secrets, _) = signed_in_with_a_master_key_and_holders(&app);

    sign_in::remove_device(&app, secrets.as_ref()).unwrap();

    assert_eq!(secrets.session(&app), None);
    let keys = MasterKeys::for_app(&app, Arc::clone(&secrets) as Arc<dyn SecretStore>);
    assert!(
        keys.load("user_1").unwrap().is_none(),
        "the Master Key is gone"
    );
    assert_eq!(kept_holder_id(&secrets, &[1u8; 32]), None);
}

#[test]
fn removing_a_device_that_keeps_nothing_does_nothing() {
    let clerk = mockito::Server::new();

    sign_in::remove_device(&app(&clerk), &MemorySecrets::default()).unwrap();
}

/// The `redirect_uri` a sign-in URL sends the browser back to.
fn redirect_uri(sign_in_url: &str) -> url::Url {
    let url = url::Url::parse(sign_in_url).unwrap();
    url::Url::parse(&query_param(&url, "redirect_uri")).unwrap()
}

/// Whether anything still listens where `redirect` points.
fn is_listening(redirect: &url::Url) -> bool {
    let addr = (redirect.host_str().unwrap(), redirect.port().unwrap());
    std::net::TcpStream::connect(addr).is_ok()
}

/// Comes back from the sign-in page at `sign_in_url` with `query`, as a browser would
/// once the user finishes there.
fn come_back(sign_in_url: &str, query: &str) {
    let url = url::Url::parse(sign_in_url).unwrap();
    let target = format!(
        "{}?{}",
        query_param(&url, "redirect_uri"),
        query.replace("{state}", &query_param(&url, "state"))
    );
    std::thread::spawn(move || reqwest::blocking::get(target).unwrap().text().unwrap());
}

fn token_endpoint(clerk: &mut mockito::Server) -> mockito::Mock {
    clerk
        .mock("POST", "/oauth/token")
        .with_body(r#"{"access_token":"at-1","refresh_token":"rt-1","expires_in":86400}"#)
        .create()
}

#[test]
fn a_sign_in_keeps_the_session_and_names_the_account() {
    let mut clerk = mockito::Server::new();
    token_endpoint(&mut clerk);
    let userinfo = clerk
        .mock("GET", "/oauth/userinfo")
        .match_header("authorization", "Bearer at-1")
        .with_body(r#"{"sub":"user_1","name":"Ada Lovelace","given_name":"Ada","family_name":"Lovelace","picture":"https://img.invalid/a.png"}"#)
        .create();
    let app = app(&clerk);
    let secrets = MemorySecrets::default();

    let sign_in = SignIn::start(&app).unwrap();
    // The profile is what names the account.
    let scopes = query_param(&url::Url::parse(sign_in.url()).unwrap(), "scope");
    assert!(scopes.split(' ').any(|s| s == "profile"), "{scopes}");
    come_back(sign_in.url(), "code=the-code&state={state}");
    let account = sign_in.finish(&secrets).unwrap();

    userinfo.assert();
    assert_eq!(account.name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(secrets.session(&app).unwrap().access_token, "at-1");
    assert_eq!(sign_in::account(&app, &secrets).unwrap(), Some(account));
}

#[test]
fn an_account_whose_profile_cannot_be_read_is_still_signed_in() {
    let mut clerk = mockito::Server::new();
    token_endpoint(&mut clerk);
    clerk
        .mock("GET", "/oauth/userinfo")
        .with_status(503)
        .create();
    let app = app(&clerk);
    let secrets = MemorySecrets::default();

    let sign_in = SignIn::start(&app).unwrap();
    come_back(sign_in.url(), "code=the-code&state={state}");
    let account = sign_in.finish(&secrets).unwrap();

    assert_eq!(account, Account::default());
    assert_eq!(sign_in::account(&app, &secrets).unwrap(), Some(account));
}

#[test]
fn with_no_session_there_is_no_account() {
    let clerk = mockito::Server::new();

    assert_eq!(
        sign_in::account(&app(&clerk), &MemorySecrets::default()).unwrap(),
        None
    );
}

#[test]
fn cancelling_a_sign_in_stops_listening_and_keeps_nothing() {
    let mut clerk = mockito::Server::new();
    let token = clerk.mock("POST", "/oauth/token").expect(0).create();
    let app = app(&clerk);
    let secrets = Arc::new(MemorySecrets::default());

    let sign_in = SignIn::start(&app).unwrap();
    let redirect = redirect_uri(sign_in.url());
    let cancel = sign_in.canceller();
    let waiting = {
        let secrets = Arc::clone(&secrets);
        std::thread::spawn(move || sign_in.finish(secrets.as_ref()))
    };
    std::thread::sleep(Duration::from_millis(100));
    assert!(is_listening(&redirect));
    cancel.cancel();
    let err = waiting.join().unwrap().unwrap_err();

    assert!(matches!(err, SignInError::Cancelled), "{err:?}");
    assert!(!is_listening(&redirect));
    assert_eq!(secrets.session(&app), None);
    token.assert();
}

#[test]
fn a_sign_in_cancelled_before_it_waits_ends_at_once() {
    let clerk = mockito::Server::new();
    let sign_in = SignIn::start(&app(&clerk)).unwrap();
    sign_in.canceller().cancel();

    let err = sign_in.finish(&MemorySecrets::default()).unwrap_err();

    assert!(matches!(err, SignInError::Cancelled), "{err:?}");
}

#[test]
fn a_sign_in_nobody_finishes_times_out_and_stops_listening() {
    let clerk = mockito::Server::new();
    let app = app(&clerk);
    let secrets = MemorySecrets::default();

    let sign_in = SignIn::start(&app)
        .unwrap()
        .with_timeout(Duration::from_millis(200));
    let redirect = redirect_uri(sign_in.url());
    let err = sign_in.finish(&secrets).unwrap_err();

    assert!(matches!(err, SignInError::TimedOut), "{err:?}");
    assert!(!is_listening(&redirect));
    assert_eq!(secrets.session(&app), None);
}

#[test]
fn a_sign_in_declined_in_the_browser_says_why() {
    let clerk = mockito::Server::new();
    let sign_in = SignIn::start(&app(&clerk)).unwrap();
    come_back(
        sign_in.url(),
        "error=access_denied&error_description=The+user+denied+access&state={state}",
    );

    let err = sign_in.finish(&MemorySecrets::default()).unwrap_err();

    assert!(
        matches!(&err, SignInError::Declined(reason) if reason == "The user denied access"),
        "{err:?}"
    );
}

#[test]
fn refreshing_the_access_token_keeps_who_signed_in() {
    let mut clerk = mockito::Server::new();
    token_endpoint(&mut clerk);
    let app = app(&clerk);
    let secrets = MemorySecrets::default();
    let ada = Account {
        name: Some("Ada Lovelace".into()),
    };
    secrets.sign_in(
        &app,
        &Session {
            access_token: "at-old".into(),
            refresh_token: Some("rt-old".into()),
            expires_at: now() + 30,
            account: Some(ada.clone()),
        },
    );

    sign_in::access_token(&app, &secrets).unwrap();

    assert_eq!(secrets.session(&app).unwrap().access_token, "at-1");
    assert_eq!(sign_in::account(&app, &secrets).unwrap(), Some(ada));
}
