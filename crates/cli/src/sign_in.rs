//! Signing in with Clerk (SPEC §4.2): `slashfs login`, and the access token every Relayer
//! call carries.
//!
//! `slashfs login` runs OAuth 2.0 Authorization Code with PKCE against the Clerk instance's
//! OAuth application, a public client. It opens the browser at Clerk's sign-in page and
//! waits for the redirect on a one-shot listener at `http://127.0.0.1:<random port>/callback`,
//! then exchanges the code for an access token and a refresh token. Under `--json` it sends
//! the sign-in URL as an `open_url` event and the App opens it (ADR-0013); see
//! [`login_json`]. `slashfs session` says whether a session is there ([`is_signed_in`]).
//!
//! The session (the tokens and when the access token expires) is stored with a
//! [`SessionStore`], which is the macOS Keychain outside tests. No Drive data is involved.
//! When the access token is about to expire, [`access_token`] refreshes it.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::json::{self, CodedError, ErrorCode, Events};

/// How long `slashfs login` waits for the browser to come back.
pub const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

/// Refresh an access token this long before it expires, so a call never carries one that
/// lapses on the way.
const REFRESH_MARGIN_SECS: u64 = 120;

/// `offline_access` is what makes Clerk issue a refresh token.
const SCOPES: &str = "offline_access";

/// A Clerk instance's OAuth application, which `slashfs` signs in through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClerkApp {
    /// The instance's Frontend API URL, which issues the tokens.
    pub issuer: String,
    /// The OAuth application's client ID.
    pub client_id: String,
}

impl ClerkApp {
    /// The key a session is stored under. A session belongs to one app on one instance.
    pub(crate) fn session_key(&self) -> String {
        format!("{} {}", self.issuer.trim_end_matches('/'), self.client_id)
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.issuer.trim_end_matches('/'))
    }
}

/// A signed-in session. Its `Debug` output leaves the tokens out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// The bearer token the Relayer checks.
    pub access_token: String,
    /// Gets a new access token without signing in again.
    pub refresh_token: Option<String>,
    /// When the access token expires, in seconds since the Unix epoch.
    pub expires_at: u64,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Where sessions are kept.
pub trait SessionStore {
    /// The session stored under `key`, if any.
    fn load(&self, key: &str) -> Result<Option<Session>>;
    /// Stores `session` under `key`, replacing any earlier one.
    fn save(&self, key: &str, session: &Session) -> Result<()>;
}

/// The macOS Keychain, as a generic password per Clerk app.
pub struct Keychain;

impl Keychain {
    const SERVICE: &str = "com.slashfs.session";
}

/// `errSecItemNotFound`.
pub(crate) const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

impl SessionStore for Keychain {
    fn load(&self, key: &str) -> Result<Option<Session>> {
        match security_framework::passwords::get_generic_password(Self::SERVICE, key) {
            Ok(bytes) => Ok(Some(
                serde_json::from_slice(&bytes)
                    .context("the stored sign-in session is unreadable")?,
            )),
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(anyhow!(
                "reading the sign-in session from the Keychain: {e}"
            )),
        }
    }

    fn save(&self, key: &str, session: &Session) -> Result<()> {
        let bytes = serde_json::to_vec(session)?;
        security_framework::passwords::set_generic_password(Self::SERVICE, key, &bytes)
            .map_err(|e| anyhow!("saving the sign-in session to the Keychain: {e}"))
    }
}

/// Opens `url` in the user's browser.
pub fn open_in_browser(url: &str) -> Result<()> {
    let status = std::process::Command::new("open")
        .arg(url)
        .status()
        .context("running `open` to show the sign-in page")?;
    anyhow::ensure!(status.success(), "`open` could not show the sign-in page");
    Ok(())
}

/// Signs in through the browser and stores the session.
///
/// `open` is handed the sign-in URL; it should show it to the user. The sign-in listens on
/// its loopback callback until the browser comes back or `timeout` passes, and stops
/// listening when it returns.
///
/// # Errors
///
/// Returns an error if the browser does not come back within `timeout`, the user
/// declines, the redirect does not match this sign-in, Clerk refuses the code, or the
/// session cannot be stored.
pub fn login(
    app: &ClerkApp,
    store: &dyn SessionStore,
    timeout: Duration,
    open: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").context("listening for the sign-in")?;
    let redirect_uri = format!(
        "http://127.0.0.1:{}/callback",
        listener.local_addr()?.port()
    );
    let verifier = random_token(32);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token(16);

    let mut url = url::Url::parse(&app.endpoint("/oauth/authorize"))
        .with_context(|| format!("the Clerk issuer {} is not a URL", app.issuer))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &app.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", SCOPES)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state);
    open(url.as_str())?;

    let (stream, params) = wait_for_callback(&listener, timeout)?;
    let outcome = (|| {
        let param = |name: &str| {
            params
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        if let Some(error) = param("error") {
            let description = param("error_description");
            if is_not_invited(error, description) {
                return Err(CodedError::new(
                    ErrorCode::NotInvited,
                    "this account is not on the slashfs invite list; sign in with the account \
                     your invite was sent to",
                )
                .into());
            }
            bail!("sign-in did not complete: {}", description.unwrap_or(error));
        }
        if param("state") != Some(state.as_str()) {
            bail!("the sign-in redirect does not belong to this login; run `slashfs login` again");
        }
        let code = param("code").context("the sign-in redirect carried no code")?;
        token_request(
            app,
            &[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &redirect_uri),
                ("client_id", &app.client_id),
                ("code_verifier", &verifier),
            ],
        )
    })();
    answer_browser(stream, outcome.is_ok());
    let tokens = outcome?;
    store.save(&app.session_key(), &tokens.into_session(None, now()))?;
    Ok(())
}

/// [`login`] under `--json`: sends the sign-in URL as an `open_url` event for the caller to
/// open, instead of opening the browser, and ends with a `result` once signed in.
///
/// # Errors
///
/// As [`login`].
pub fn login_json(
    app: &ClerkApp,
    store: &dyn SessionStore,
    timeout: Duration,
    events: &mut Events<impl Write>,
) -> Result<()> {
    login(app, store, timeout, |url| {
        events.open_url(url);
        Ok(())
    })?;
    events.result(json::LoginResult {});
    Ok(())
}

/// Whether `store` holds a session for `app` that is fresh or can be refreshed. Clerk is not
/// asked, so a session revoked there still counts until it is next used.
///
/// # Errors
///
/// Returns an error if the store fails.
pub fn is_signed_in(app: &ClerkApp, store: &dyn SessionStore) -> Result<bool> {
    Ok(store.load(&app.session_key())?.is_some_and(|session| {
        session.refresh_token.is_some() || session.expires_at > now() + REFRESH_MARGIN_SECS
    }))
}

/// `session` under `--json`: a `result` saying whether this Mac is signed in to `app`.
///
/// # Errors
///
/// Returns an error if the store fails.
pub fn session_json(
    app: &ClerkApp,
    store: &dyn SessionStore,
    events: &mut Events<impl Write>,
) -> Result<()> {
    let signed_in = is_signed_in(app, store)?;
    events.result(json::SessionResult { signed_in });
    Ok(())
}

/// The error codes of Clerk's sign-up restrictions, which turn away an account that isn't
/// invited: restricted sign-up mode, waitlist mode, and the allowlist.
const NOT_INVITED_CODES: [&str; 3] = [
    "sign_up_mode_restricted",
    "sign_up_restricted_waitlist",
    "not_allowed_access",
];

/// Whether the redirect's OAuth `error`, with its `description`, says Clerk turned the
/// account away for not being invited.
fn is_not_invited(error: &str, description: Option<&str>) -> bool {
    NOT_INVITED_CODES
        .iter()
        .any(|code| error == *code || description.is_some_and(|d| d.contains(code)))
}

/// The access token for `app`, refreshed first if it is about to expire.
///
/// # Errors
///
/// Returns an error telling the user to run `slashfs login` if there is no session or it
/// can no longer be refreshed, or if the store fails.
pub fn access_token(app: &ClerkApp, store: &dyn SessionStore) -> Result<String> {
    let key = app.session_key();
    let session = store
        .load(&key)?
        .ok_or_else(|| anyhow!("you are not signed in; run `slashfs login`"))?;
    let now = now();
    if session.expires_at > now + REFRESH_MARGIN_SECS {
        return Ok(session.access_token);
    }
    let refresh_token = session
        .refresh_token
        .ok_or_else(|| anyhow!("your sign-in has expired; run `slashfs login`"))?;
    let tokens = token_request(
        app,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
            ("client_id", &app.client_id),
        ],
    )
    .map_err(|e| match e.downcast_ref::<Refused>() {
        Some(_) => anyhow!("your sign-in has expired or was revoked; run `slashfs login`"),
        None => e,
    })?;
    let session = tokens.into_session(Some(refresh_token), now);
    store.save(&key, &session)?;
    Ok(session.access_token)
}

/// The access token for one Clerk app, taken from a session store before every Relayer
/// call and refreshed when it is about to expire. A mount lives longer than a token.
pub struct SessionToken<T> {
    app: ClerkApp,
    store: T,
}

impl<T: SessionStore> SessionToken<T> {
    /// The tokens of `app`'s session in `store`.
    pub fn new(app: ClerkApp, store: T) -> Self {
        Self { app, store }
    }
}

impl<T: SessionStore + Send + Sync> slashfs_core::relayer::AccessToken for SessionToken<T> {
    fn access_token(&self) -> std::result::Result<String, String> {
        access_token(&self.app, &self.store).map_err(|e| format!("{e:#}"))
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

impl TokenResponse {
    /// Keeps `previous_refresh` when Clerk does not rotate the refresh token.
    fn into_session(self, previous_refresh: Option<String>, now: u64) -> Session {
        Session {
            access_token: self.access_token,
            refresh_token: self.refresh_token.or(previous_refresh),
            // Clerk's OAuth access tokens last a day; assume an hour if it doesn't say.
            expires_at: now + self.expires_in.unwrap_or(3600),
        }
    }
}

/// Clerk turned a token request down (a bad or revoked code or refresh token).
#[derive(Debug, thiserror::Error)]
#[error("Clerk refused the sign-in: {0}")]
struct Refused(String);

#[derive(Deserialize)]
struct OAuthError {
    error: String,
    error_description: Option<String>,
}

fn token_request(app: &ClerkApp, form: &[(&str, &str)]) -> Result<TokenResponse> {
    let url = app.endpoint("/oauth/token");
    let response = reqwest::blocking::Client::new()
        .post(&url)
        .form(form)
        .timeout(Duration::from_secs(30))
        .send()
        .with_context(|| format!("could not reach Clerk at {url}"))?;
    let status = response.status();
    let body = response.text().context("reading Clerk's answer")?;
    if status.is_success() {
        return serde_json::from_str(&body).context("Clerk's token answer is unreadable");
    }
    let reason = serde_json::from_str::<OAuthError>(&body)
        .map(|e| e.error_description.unwrap_or(e.error))
        .unwrap_or_else(|_| status.to_string());
    if status.is_client_error() {
        return Err(Refused(reason).into());
    }
    bail!("Clerk could not complete the sign-in ({status}): {reason}")
}

/// Waits for the browser's redirect to `/callback` and returns its connection and query.
fn wait_for_callback(
    listener: &TcpListener,
    timeout: Duration,
) -> Result<(TcpStream, Vec<(String, String)>)> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                let Some(target) = request_target(&stream) else {
                    continue;
                };
                let url = url::Url::parse(&format!("http://127.0.0.1{target}"))?;
                if url.path() != "/callback" {
                    // Browsers also ask for /favicon.ico and the like.
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    );
                    continue;
                }
                let params = url.query_pairs().into_owned().collect();
                return Ok((stream, params));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(timed_out(timeout).into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e).context("waiting for the sign-in"),
        }
    }
}

/// Why a sign-in that waited `timeout` for the browser ended.
fn timed_out(timeout: Duration) -> CodedError {
    CodedError::new(
        ErrorCode::SignInTimedOut,
        format!(
            "sign-in timed out: nobody finished signing in in the browser within {} minutes",
            timeout.as_secs() / 60
        ),
    )
}

/// The target of an HTTP request (`/callback?code=...`), with its headers read off.
fn request_target(stream: &TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let target = line.strip_prefix("GET ")?.split(' ').next()?.to_string();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 || header == "\r\n" {
            break;
        }
    }
    Some(target)
}

fn answer_browser(mut stream: TcpStream, signed_in: bool) {
    let message = if signed_in {
        "Signed in to slashfs. You can close this tab."
    } else {
        "Sign-in to slashfs did not complete. slashfs says why."
    };
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>slashfs</title><p style=\"font: 16px system-ui; margin: 3em\">{message}</p>"
    );
    // The CLI reports the outcome either way, so a closed tab is not an error.
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::Matcher;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MemoryStore(RefCell<HashMap<String, Session>>);

    impl SessionStore for MemoryStore {
        fn load(&self, key: &str) -> Result<Option<Session>> {
            Ok(self.0.borrow().get(key).cloned())
        }
        fn save(&self, key: &str, session: &Session) -> Result<()> {
            self.0.borrow_mut().insert(key.to_string(), session.clone());
            Ok(())
        }
    }

    impl MemoryStore {
        fn only(&self) -> Option<Session> {
            self.0.borrow().values().next().cloned()
        }
    }

    fn app(clerk: &mockito::Server) -> ClerkApp {
        ClerkApp {
            issuer: clerk.url(),
            client_id: "slashfs-cli".to_string(),
        }
    }

    /// A browser that signs the user in: it follows the sign-in URL straight to the
    /// redirect, sending back `query` (with `{state}` replaced by the request's state).
    /// It records what it was asked to open.
    fn browser(
        query: &'static str,
        opened: Arc<Mutex<Option<url::Url>>>,
    ) -> impl FnOnce(&str) -> Result<()> {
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

    /// The CLI's stdout as the App reads it: it keeps every line, and opens the URL of an
    /// `open_url` event with `browser`.
    struct AppStdout<B> {
        written: Vec<u8>,
        browser: Option<B>,
    }

    impl<B: FnOnce(&str) -> Result<()>> Write for AppStdout<B> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            // `Events` writes each event as one whole line.
            self.written.extend_from_slice(buf);
            let event: serde_json::Value = serde_json::from_slice(buf).unwrap();
            if event["event"] == "open_url"
                && let Some(browser) = self.browser.take()
            {
                browser(event["url"].as_str().unwrap()).unwrap();
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// What `slashfs login --json` writes, signing in to `app` with `store`, when the App
    /// opens its URL with `browser`.
    fn login_stream(
        app: &ClerkApp,
        store: &dyn SessionStore,
        timeout: Duration,
        browser: impl FnOnce(&str) -> Result<()>,
    ) -> String {
        let mut stdout = AppStdout {
            written: Vec::new(),
            browser: Some(browser),
        };
        let mut events = Events::new(&mut stdout);
        // As `run_json` ends a command that fails.
        if let Err(err) = login_json(app, store, timeout, &mut events) {
            events.failed(&err);
        }
        String::from_utf8(stdout.written).unwrap()
    }

    /// `stream` with its `open_url` event's URL replaced by `recording`'s, once that URL
    /// is checked to be a sign-in at `app`. Each sign-in has its own port, PKCE challenge
    /// and state, so no two URLs are the same.
    fn as_recorded(stream: &str, app: &ClerkApp, recording: &str) -> String {
        let recorded_url = |stream: &str| -> String {
            let first: serde_json::Value =
                serde_json::from_str(stream.lines().next().unwrap()).unwrap();
            assert_eq!(first["event"], "open_url", "{first}");
            first["url"].as_str().unwrap().to_string()
        };
        let url = url::Url::parse(&recorded_url(stream)).unwrap();
        assert_eq!(
            url.as_str().split('?').next(),
            Some(app.endpoint("/oauth/authorize").as_str())
        );
        assert_eq!(query_param(&url, "client_id"), app.client_id);
        assert_eq!(query_param(&url, "code_challenge_method"), "S256");
        let redirect = url::Url::parse(&query_param(&url, "redirect_uri")).unwrap();
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert_eq!(redirect.path(), "/callback");
        stream.replacen(
            &serde_json::to_string(url.as_str()).unwrap(),
            &serde_json::to_string(&recorded_url(recording)).unwrap(),
            1,
        )
    }

    #[test]
    fn login_with_json_sends_the_sign_in_url_and_ends_with_a_result_once_signed_in() {
        let mut clerk = mockito::Server::new();
        let token = clerk
            .mock("POST", "/oauth/token")
            .with_body(r#"{"access_token":"at-1","refresh_token":"rt-1","expires_in":86400}"#)
            .create();
        let app = app(&clerk);
        let store = MemoryStore::default();
        let recording = include_str!("../../../fixtures/cli-json/login-signed-in.jsonl");

        let stream = login_stream(
            &app,
            &store,
            CALLBACK_TIMEOUT,
            browser("code=the-code&state={state}", Arc::default()),
        );

        assert_eq!(as_recorded(&stream, &app, recording), recording);
        token.assert();
        assert_eq!(store.only().unwrap().access_token, "at-1");
    }

    #[test]
    fn login_with_json_that_nobody_finishes_in_time_ends_with_a_timeout_error() {
        let clerk = mockito::Server::new();
        let app = app(&clerk);
        let store = MemoryStore::default();
        let recording = include_str!("../../../fixtures/cli-json/login-timed-out.jsonl");
        // An App that is sent the URL and never opens it.
        let never_opened = |_: &str| Ok(());

        let stream = login_stream(&app, &store, Duration::from_millis(200), never_opened);

        // The error says how long it waited, which here is not the recording's 5 minutes.
        let stream = as_recorded(&stream, &app, recording);
        let (open_url, error) = stream.split_once('\n').unwrap();
        let (recorded_open_url, recorded_error) = recording.split_once('\n').unwrap();
        assert_eq!(open_url, recorded_open_url);
        let code =
            |line: &str| serde_json::from_str::<serde_json::Value>(line).unwrap()["code"].clone();
        assert_eq!(code(error), code(recorded_error), "{stream}");
        assert_eq!(store.only(), None);
    }

    #[test]
    fn the_timeout_after_five_minutes_matches_the_recording() {
        let recording = include_str!("../../../fixtures/cli-json/login-timed-out.jsonl");
        let mut out = Vec::new();

        Events::new(&mut out).failed(&timed_out(CALLBACK_TIMEOUT).into());

        assert_eq!(
            String::from_utf8(out).unwrap(),
            recording.lines().nth(1).unwrap().to_string() + "\n"
        );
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
        let store = MemoryStore::default();
        let opened = Arc::new(Mutex::new(None));

        login(
            &app(&clerk),
            &store,
            CALLBACK_TIMEOUT,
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
        let session = store.only().unwrap();
        assert_eq!(session.access_token, "at-1");
        assert_eq!(session.refresh_token.as_deref(), Some("rt-1"));
        assert!(session.expires_at >= now() + 86_000);
    }

    #[test]
    fn login_refuses_a_redirect_with_another_state_and_stores_nothing() {
        let mut clerk = mockito::Server::new();
        let token = clerk.mock("POST", "/oauth/token").expect(0).create();
        let store = MemoryStore::default();

        let err = login(
            &app(&clerk),
            &store,
            CALLBACK_TIMEOUT,
            browser("code=the-code&state=forged", Arc::default()),
        )
        .unwrap_err();

        token.assert();
        assert!(err.to_string().contains("does not belong"), "{err}");
        assert_eq!(store.only(), None);
    }

    #[test]
    fn login_reports_a_declined_sign_in() {
        let clerk = mockito::Server::new();
        let store = MemoryStore::default();

        let err = login(
            &app(&clerk),
            &store,
            CALLBACK_TIMEOUT,
            browser(
                "error=access_denied&error_description=The+user+denied+access&state={state}",
                Arc::default(),
            ),
        )
        .unwrap_err();

        assert!(err.to_string().contains("The user denied access"), "{err}");
        assert_eq!(
            ErrorCode::of(&err),
            ErrorCode::Other,
            "only an uninvited account is not_invited"
        );
        assert_eq!(store.only(), None);
    }

    fn session_stream(app: &ClerkApp, store: &dyn SessionStore) -> String {
        let mut out = Vec::new();
        session_json(app, store, &mut Events::new(&mut out)).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_mac_with_a_session_that_can_be_refreshed_is_signed_in() {
        let clerk = mockito::Server::new();
        let app = app(&clerk);
        let store = MemoryStore::default();
        let expired = Session {
            access_token: "at-old".into(),
            refresh_token: Some("rt".into()),
            expires_at: now() - 10,
        };
        store.save(&app.session_key(), &expired).unwrap();

        assert_eq!(
            session_stream(&app, &store),
            include_str!("../../../fixtures/cli-json/session-signed-in.jsonl")
        );
    }

    #[test]
    fn a_mac_whose_session_expired_with_no_way_to_refresh_it_is_signed_out() {
        let clerk = mockito::Server::new();
        let app = app(&clerk);
        let store = MemoryStore::default();
        let expired = Session {
            access_token: "at-old".into(),
            refresh_token: None,
            expires_at: now() - 10,
        };
        store.save(&app.session_key(), &expired).unwrap();

        assert_eq!(
            session_stream(&app, &store),
            include_str!("../../../fixtures/cli-json/session-signed-out.jsonl")
        );
    }

    #[test]
    fn with_no_session_the_user_is_told_to_log_in() {
        let clerk = mockito::Server::new();

        let err = access_token(&app(&clerk), &MemoryStore::default()).unwrap_err();

        assert!(err.to_string().contains("slashfs login"), "{err}");
    }

    #[test]
    fn a_fresh_access_token_is_used_as_is() {
        let mut clerk = mockito::Server::new();
        let token = clerk.mock("POST", "/oauth/token").expect(0).create();
        let app = app(&clerk);
        let store = MemoryStore::default();
        let session = Session {
            access_token: "at-fresh".into(),
            refresh_token: Some("rt".into()),
            expires_at: now() + 3600,
        };
        store.save(&app.session_key(), &session).unwrap();

        assert_eq!(access_token(&app, &store).unwrap(), "at-fresh");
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
        let store = MemoryStore::default();
        let expiring = Session {
            access_token: "at-old".into(),
            refresh_token: Some("rt-old".into()),
            expires_at: now() + 30,
        };
        store.save(&app.session_key(), &expiring).unwrap();

        assert_eq!(access_token(&app, &store).unwrap(), "at-new");

        token.assert();
        let stored = store.only().unwrap();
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
        let store = MemoryStore::default();
        let expired = Session {
            access_token: "at-old".into(),
            refresh_token: Some("rt-old".into()),
            expires_at: now() - 10,
        };
        store.save(&app.session_key(), &expired).unwrap();

        let err = access_token(&app, &store).unwrap_err();

        assert!(err.to_string().contains("slashfs login"), "{err}");
    }
}
