//! Signing in with Clerk (SPEC §4.2), and the access token every Relayer call carries.
//!
//! [`login`] runs OAuth 2.0 Authorization Code with PKCE against the Clerk instance's OAuth
//! application, a public client. It opens the system browser at Clerk's sign-in page and
//! waits for the redirect on a one-shot listener at `http://127.0.0.1:<random port>/callback`,
//! then exchanges the code for an access token and a refresh token.
//!
//! The session (the tokens and when the access token expires) is kept in a
//! [`SecretStore`], one per Clerk app. No Drive data is involved. When the access token is
//! about to expire, [`access_token`] refreshes it.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::secrets::{SecretKind, SecretStore};

/// How long `slashfs login` waits for the browser to come back.
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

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
    /// The account the app's secrets are kept under in a [`SecretStore`]: its session, and
    /// with a user ID after it, each Master Key. A session belongs to one app on one
    /// instance.
    pub(crate) fn account(&self) -> String {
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

/// `app`'s session in `secrets`, if there is one.
pub(crate) fn load_session(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<Option<Session>> {
    let Some(bytes) = secrets.load(SecretKind::Session, &app.account())? else {
        return Ok(None);
    };
    let session =
        serde_json::from_slice(&bytes).context("the stored sign-in session is unreadable")?;
    Ok(Some(session))
}

/// Keeps `session` as `app`'s session in `secrets`.
pub(crate) fn save_session(
    app: &ClerkApp,
    secrets: &dyn SecretStore,
    session: &Session,
) -> Result<()> {
    let bytes = serde_json::to_vec(session)?;
    secrets.save(SecretKind::Session, &app.account(), &bytes)
}

/// Signs in through the browser and keeps the session in `secrets`.
///
/// `open` is handed the sign-in URL; it should show it to the user in the system browser.
///
/// # Errors
///
/// Returns an error if the browser does not come back within five minutes, the user
/// declines, the redirect does not match this sign-in, Clerk refuses the code, or the
/// session cannot be kept.
pub fn login(
    app: &ClerkApp,
    secrets: &dyn SecretStore,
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

    let (stream, params) = wait_for_callback(&listener, CALLBACK_TIMEOUT)?;
    let outcome = (|| {
        let param = |name: &str| {
            params
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        if let Some(error) = param("error") {
            let detail = param("error_description").unwrap_or(error);
            bail!("sign-in did not complete: {detail}");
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
    save_session(app, secrets, &tokens.into_session(None, now()))
}

/// The access token for `app`, refreshed first if it is about to expire.
///
/// # Errors
///
/// Returns an error telling the user to run `slashfs login` if there is no session or it
/// can no longer be refreshed, or if the store fails.
pub fn access_token(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<String> {
    let session = load_session(app, secrets)?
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
    save_session(app, secrets, &session)?;
    Ok(session.access_token)
}

/// The access token for one Clerk app, taken from a [`SecretStore`] before every Relayer
/// call and refreshed when it is about to expire. A mount lives longer than a token.
pub struct SessionToken {
    app: ClerkApp,
    secrets: Arc<dyn SecretStore>,
}

impl SessionToken {
    /// The tokens of `app`'s session in `secrets`.
    #[must_use]
    pub fn new(app: ClerkApp, secrets: Arc<dyn SecretStore>) -> Self {
        Self { app, secrets }
    }
}

impl std::fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionToken")
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

impl slashfs_core::relayer::AccessToken for SessionToken {
    fn access_token(&self) -> std::result::Result<String, String> {
        access_token(&self.app, self.secrets.as_ref()).map_err(|e| format!("{e:#}"))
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
                    bail!("sign-in timed out: the browser did not come back within {timeout:?}");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e).context("waiting for the sign-in"),
        }
    }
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
        "Signed in to slashfs. You can close this tab and go back to the terminal."
    } else {
        "Sign-in to slashfs did not complete. The terminal says why."
    };
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>slashfs</title><p style=\"font: 16px system-ui; margin: 3em\">{message}</p>"
    );
    // The terminal reports the outcome either way, so a closed tab is not an error.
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
