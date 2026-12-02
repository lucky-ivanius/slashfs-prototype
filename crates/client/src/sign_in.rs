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

use crate::agents::AgentToken;
use crate::network::Access;
use crate::secrets::{SecretKind, SecretStore};

const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

const CALLBACK_POLL: Duration = Duration::from_millis(50);

const REFRESH_MARGIN_SECS: u64 = 120;

const SCOPES: &str = "offline_access profile";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClerkApp {
    pub issuer: String,
    pub client_id: String,
}

impl ClerkApp {
    pub(crate) fn account(&self) -> String {
        format!("{} {}", self.issuer.trim_end_matches('/'), self.client_id)
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.issuer.trim_end_matches('/'))
    }
}

/// A Clerk sign-in session, kept in the [`SecretStore`]. Its `Debug` output leaves the tokens out
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// When the access token expires, in seconds since the Unix epoch
    pub expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub name: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("sign-in was cancelled")]
    Cancelled,
    #[error(
        "sign-in timed out: nobody finished signing in in the browser. If your account \
         isn't on the invite list, the sign-in page won't let you finish"
    )]
    TimedOut,
    #[error("sign-in did not complete: {0}")]
    Declined(String),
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

pub(crate) fn load_session(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<Option<Session>> {
    let Some(bytes) = secrets.load(SecretKind::Session, &app.account())? else {
        return Ok(None);
    };
    let session =
        serde_json::from_slice(&bytes).context("the stored sign-in session is unreadable")?;
    Ok(Some(session))
}

pub(crate) fn save_session(
    app: &ClerkApp,
    secrets: &dyn SecretStore,
    session: &Session,
) -> Result<()> {
    let bytes = serde_json::to_vec(session)?;
    secrets.save(SecretKind::Session, &app.account(), &bytes)
}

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
    /// Starts an OAuth sign-in with PKCE, listening on a loopback port for the browser's redirect.
    /// The front end opens [`url`](Self::url) itself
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

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Where the browser returns to when the sign-in finishes, on this machine's loopback
    #[must_use]
    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    /// The loopback port of [`redirect_uri`](Self::redirect_uri), to forward over SSH
    #[must_use]
    pub fn redirect_port(&self) -> u16 {
        self.listener.local_addr().map_or(0, |addr| addr.port())
    }

    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[must_use]
    pub fn canceller(&self) -> CancelSignIn {
        CancelSignIn(Arc::clone(&self.cancelled))
    }

    /// Blocks until the browser redirects back, the timeout passes or the sign-in is cancelled,
    /// then keeps the new session in `secrets`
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

#[derive(Clone, Debug)]
pub struct CancelSignIn(Arc<AtomicBool>);

impl CancelSignIn {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Who an operation runs as: the Agent whose token is given, which wins, or else the account
/// whose session is in the secret store
#[derive(Clone)]
pub enum SignedIn {
    Agent(AgentToken),
    Account(Arc<dyn SecretStore>),
}

impl std::fmt::Debug for SignedIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Agent(token) => f.debug_tuple("Agent").field(token).finish(),
            Self::Account(_) => f.write_str("Account"),
        }
    }
}

/// An operation needs an account, and an Agent token is given
#[derive(Debug, thiserror::Error)]
#[error("this needs an account, but an Agent token is given")]
pub struct NeedsAccount;

/// Signing in as an account needs a secret store, and this platform has none
#[derive(Debug, thiserror::Error)]
#[error("there is no secret store here to keep an account's session in")]
pub struct NoSecretStore;

impl SignedIn {
    /// The Agent of `agent_token` if given, otherwise the account in `secrets`. Whether that
    /// account is signed in shows only when its session is used
    ///
    /// # Errors
    ///
    /// [`NoSecretStore`] when neither is given
    pub fn resolve(
        agent_token: Option<AgentToken>,
        secrets: Option<Arc<dyn SecretStore>>,
    ) -> Result<Self, NoSecretStore> {
        match (agent_token, secrets) {
            (Some(token), _) => Ok(Self::Agent(token)),
            (None, Some(secrets)) => Ok(Self::Account(secrets)),
            (None, None) => Err(NoSecretStore),
        }
    }

    /// The account's secret store, for an operation only an account may run
    ///
    /// # Errors
    ///
    /// [`NeedsAccount`] when signed in as an Agent
    pub fn into_account(self) -> Result<Arc<dyn SecretStore>, NeedsAccount> {
        match self {
            Self::Account(secrets) => Ok(secrets),
            Self::Agent(_) => Err(NeedsAccount),
        }
    }

    /// What Commits to 0G are signed in with
    #[must_use]
    pub fn access(&self) -> Access {
        match self {
            Self::Agent(token) => Access::Agent(token.clone()),
            Self::Account(secrets) => Access::Write(Arc::clone(secrets)),
        }
    }
}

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

pub fn account(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<Option<Account>> {
    Ok(load_session(app, secrets)?.map(|session| session.account.unwrap_or_default()))
}

pub fn sign_out(app: &ClerkApp, secrets: &dyn SecretStore) -> Result<()> {
    secrets.delete(SecretKind::Session, &app.account())
}

/// The session's access token. Within two minutes of expiry it refreshes the token with Clerk
/// and saves the new session first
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

pub struct SessionToken {
    app: ClerkApp,
    secrets: Arc<dyn SecretStore>,
}

impl SessionToken {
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

impl slashfs_core::coordinator::AccessToken for SessionToken {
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
    fn into_session(self, previous_refresh: Option<String>, now: u64) -> Session {
        Session {
            access_token: self.access_token,
            refresh_token: self.refresh_token.or(previous_refresh),
            expires_at: now + self.expires_in.unwrap_or(3600),
            account: None,
        }
    }
}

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

#[derive(Deserialize)]
struct UserInfo {
    name: Option<String>,
    preferred_username: Option<String>,
}

fn read_account(app: &ClerkApp, access_token: &str) -> Result<Account> {
    let url = app.endpoint("/oauth/userinfo");
    let info: UserInfo = reqwest::blocking::Client::new()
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
