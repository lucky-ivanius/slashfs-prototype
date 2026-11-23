//! Signing in with Clerk (SPEC §4.2), and the access token every Relayer call carries.
//!
//! A [`SignIn`] runs OAuth 2.0 Authorization Code with PKCE against the Clerk instance's
//! OAuth application, a public client. It listens for the redirect on a one-shot listener at
//! `http://127.0.0.1:<random port>/callback`, and gives the front end Clerk's sign-in page to
//! show in the system browser. Once the browser comes back, it exchanges the code for an
//! access token and a refresh token, and reads the account's profile to name it. A front end
//! can cancel it while it waits, and it gives up after five minutes; either way nothing is
//! left listening. [`login`] does all of that in one call, for a terminal.
//!
//! The session (the tokens, when the access token expires, and the [`Account`]) is kept in
//! a [`SecretStore`], one per Clerk app. No Drive data is involved. When the access token is
//! about to expire, [`access_token`] refreshes it. [`sign_out`] deletes the session.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::secrets::{SecretKind, SecretStore};

/// How long a sign-in waits for the browser to come back.
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

/// How often a waiting sign-in looks for the browser, and for a cancel.
const CALLBACK_POLL: Duration = Duration::from_millis(50);

/// Refresh an access token this long before it expires, so a call never carries one that
/// lapses on the way.
const REFRESH_MARGIN_SECS: u64 = 120;

/// `offline_access` is what makes Clerk issue a refresh token, and `profile` what lets the
/// sign-in read the account's name. They are the scopes the slashfs OAuth application
/// allows.
const SCOPES: &str = "offline_access profile";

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
    /// Who signed in. Sessions kept before accounts were recorded have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
}

/// Who is signed in, as their Clerk profile names them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// The account's name. `None` if the profile has none, or the sign-in couldn't read
    /// it.
    pub name: Option<String>,
}

/// Why a [`SignIn`] ended without signing in. The messages are for a terminal; a UI
/// words the cases itself.
#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    /// The front end cancelled it.
    #[error("sign-in was cancelled")]
    Cancelled,
    /// The browser didn't come back in time. Clerk turns an account that isn't invited
    /// away on its own sign-in page and never redirects back, so that ends here too.
    #[error(
        "sign-in timed out: nobody finished signing in in the browser. If your account \
         isn't on the invite list, the sign-in page won't let you finish"
    )]
    TimedOut,
    /// The browser came back with an error, such as the user declining access. It holds
    /// Clerk's description.
    #[error("sign-in did not complete: {0}")]
    Declined(String),
    /// Anything else: a redirect that doesn't match, Clerk refusing the code or being
    /// unreachable, or the store failing.
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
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

/// A sign-in in progress: a listener waiting for the browser to come back from Clerk's
/// sign-in page. Dropping it stops listening.
pub struct SignIn {
    app: ClerkApp,
    listener: TcpListener,
    url: String,
    redirect_uri: String,
    verifier: String,
    state: String,
    timeout: Duration,
    cancelled: Arc<AtomicBool>,
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn")
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

impl SignIn {
    /// Starts signing in to `app`: listens for the browser's redirect, and makes the
    /// sign-in page's URL.
    ///
    /// # Errors
    ///
    /// Returns an error if it can't listen on the loopback interface, or the issuer is not
    /// a URL.
    pub fn start(app: &ClerkApp) -> Result<Self> {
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
        Ok(Self {
            app: app.clone(),
            listener,
            url: url.into(),
            redirect_uri,
            verifier,
            state,
            timeout: CALLBACK_TIMEOUT,
            cancelled: Arc::default(),
        })
    }

    /// Clerk's sign-in page, for the front end to show in the system browser.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Waits `timeout` for the browser instead of five minutes.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A handle that cancels this sign-in from another thread.
    #[must_use]
    pub fn canceller(&self) -> CancelSignIn {
        CancelSignIn(Arc::clone(&self.cancelled))
    }

    /// Waits for the browser to come back, then exchanges the code for a session, keeps
    /// it in `secrets`, and returns who signed in. The listener has stopped by the time it
    /// returns, whatever the outcome.
    ///
    /// An account whose profile can't be read still signs in, with no name.
    ///
    /// # Errors
    ///
    /// Returns [`SignInError::Cancelled`] once [`CancelSignIn::cancel`] is called,
    /// [`SignInError::TimedOut`] if the browser does not come back in time,
    /// [`SignInError::Declined`] if it comes back with an error, and
    /// [`SignInError::Failed`] if the redirect does not match this sign-in, Clerk refuses
    /// the code, or the session cannot be kept.
    pub fn finish(self, secrets: &dyn SecretStore) -> Result<Account, SignInError> {
        let Self {
            app,
            listener,
            redirect_uri,
            verifier,
            state,
            timeout,
            cancelled,
            ..
        } = self;
        let (stream, params) = wait_for_callback(&listener, timeout, &cancelled)?;
        drop(listener);

        let param = |name: &str| {
            params
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let outcome = (|| {
            if let Some(error) = param("error") {
                let detail = param("error_description").unwrap_or(error);
                return Err(SignInError::Declined(detail.to_string()));
            }
            if param("state") != Some(state.as_str()) {
                return Err(anyhow!(
                    "the sign-in redirect does not belong to this sign-in; sign in again"
                )
                .into());
            }
            let code = param("code").context("the sign-in redirect carried no code")?;
            let tokens = token_request(
                &app,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &redirect_uri),
                    ("client_id", &app.client_id),
                    ("code_verifier", &verifier),
                ],
            )?;
            Ok(tokens)
        })();
        answer_browser(stream, outcome.is_ok());

        let mut session = outcome?.into_session(None, now());
        let account = read_account(&app, &session.access_token).unwrap_or_else(|error| {
            tracing::warn!(
                error = format!("{error:#}"),
                "could not read the account's profile"
            );
            Account::default()
        });
        session.account = Some(account.clone());
        save_session(&app, secrets, &session)?;
        Ok(account)
    }
}

/// Cancels the [`SignIn`] it came from.
#[derive(Clone, Debug)]
pub struct CancelSignIn(Arc<AtomicBool>);

impl CancelSignIn {
    /// Makes the sign-in stop waiting and return [`SignInError::Cancelled`] within a moment.
    /// Once it has kept a session, cancelling does nothing.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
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
    let sign_in = SignIn::start(app)?;
    open(sign_in.url())?;
    sign_in.finish(secrets)?;
    Ok(())
}

/// Who is signed in to `app`, if anyone. It reads only `secrets`.
///
/// # Errors
///
/// Returns an error if the store fails or the session it keeps is unreadable.
pub fn account(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<Option<Account>> {
    Ok(load_session(app, secrets)?.map(|session| session.account.unwrap_or_default()))
}

/// Signs out of `app`: deletes the Writer Lease holder IDs kept for restarts (ADR-0012),
/// then its session, from `secrets`. The account's Master Key stays, so signing back in
/// needs no Recovery Phrase. The session goes last, so a sign-out that fails leaves the
/// user signed in, to try again.
///
/// # Errors
///
/// Returns an error if the store can't be written.
pub fn sign_out(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<()> {
    secrets
        .delete_all(SecretKind::LeaseHolder)
        .context("deleting the Writer Lease holder IDs")?;
    secrets.delete(SecretKind::Session, &app.account())
}

/// Takes this device off slashfs: signs out of `app` as [`sign_out`] does, and deletes
/// every Master Key `secrets` keeps as well, so opening the Drives here again needs the
/// Recovery Phrase. The Master Keys go first, so a removal that fails part way leaves the
/// user signed in, to try again.
///
/// # Errors
///
/// Returns an error if the store can't be written.
pub fn remove_device(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<()> {
    secrets
        .delete_all(SecretKind::MasterKey)
        .context("deleting the Master Key")?;
    sign_out(app, secrets)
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
    let session = Session {
        account: session.account,
        ..tokens.into_session(Some(refresh_token), now)
    };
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
            account: None,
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

/// A client for Clerk's endpoints that trusts only the TLS roots built into the binary
/// (ADR-0013).
fn http_client() -> Result<reqwest::blocking::Client> {
    slashfs_http::blocking_client_builder()
        .build()
        .context("could not set up the HTTP client for Clerk")
}

fn token_request(app: &ClerkApp, form: &[(&str, &str)]) -> Result<TokenResponse> {
    let url = app.endpoint("/oauth/token");
    let response = http_client()?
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

/// The parts of Clerk's userinfo answer that name the account.
#[derive(Deserialize)]
struct UserInfo {
    name: Option<String>,
    preferred_username: Option<String>,
}

/// The signed-in account, from Clerk's userinfo endpoint.
fn read_account(app: &ClerkApp, access_token: &str) -> Result<Account> {
    let url = app.endpoint("/oauth/userinfo");
    let info: UserInfo = http_client()?
        .get(&url)
        .bearer_auth(access_token)
        .timeout(Duration::from_secs(30))
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .with_context(|| format!("asking Clerk at {url} who signed in"))?
        .json()
        .context("Clerk's userinfo answer is unreadable")?;
    let non_empty = |s: Option<String>| s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    Ok(Account {
        name: non_empty(info.name).or_else(|| non_empty(info.preferred_username)),
    })
}

/// Waits for the browser's redirect to `/callback` and returns its connection and query.
fn wait_for_callback(
    listener: &TcpListener,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<(TcpStream, Vec<(String, String)>), SignInError> {
    listener
        .set_nonblocking(true)
        .context("waiting for the sign-in")?;
    let deadline = Instant::now() + timeout;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(SignInError::Cancelled);
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let Some(target) = request_target(&stream) else {
                    continue;
                };
                let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{target}")) else {
                    continue;
                };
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
                    return Err(SignInError::TimedOut);
                }
                std::thread::sleep(CALLBACK_POLL);
            }
            Err(e) => return Err(anyhow!(e).context("waiting for the sign-in").into()),
        }
    }
}

/// The target of an HTTP request (`/callback?code=...`), with its headers read off.
fn request_target(stream: &TcpStream) -> Option<String> {
    stream.set_nonblocking(false).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .ok()?;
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
        "Sign-in to slashfs did not complete. Go back to slashfs to see why."
    };
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>slashfs</title><p style=\"font: 16px system-ui; margin: 3em\">{message}</p>"
    );
    // The front end reports the outcome either way, so a closed tab is not an error.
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
