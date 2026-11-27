//! `slashfs-client` for the macOS app, through UniFFI (ADR-0013).
//!
//! The app makes one [`Client`] for its build's network and calls it from Swift. Every call
//! that touches the network or the Keychain is `async`: it runs on a thread of its own, so
//! Swift can await it from the main actor. Failures come back as a [`ClientError`] whose
//! cases a UI can tell apart; the app words them itself, as it words everything else.
//!
//! The Drives are in [`drives`]: listing them, mounting and unmounting them by Drive ID, and
//! a [`MountListener`] that hears about every mount as it changes. Making shared Workspaces
//! and adding their Members is in [`workspaces`]. The Agents window's calls are in
//! [`agents`].
//!
//! Sign-in takes three calls: [`Client::begin_sign_in`] starts listening for the browser
//! and returns Clerk's sign-in page for the app to open, [`Client::finish_sign_in`] waits
//! for the user to finish there, and [`Client::cancel_sign_in`] stops the wait. Only one
//! sign-in runs at a time. [`Client::sign_out`] deletes the session and keeps the Master
//! Key. Nothing deletes the Master Key, which iCloud Keychain syncs to the user's other
//! Macs (ADR-0019).
//!
//! The API carries no macOS types, though the secret store behind it is the macOS data
//! protection keychain, or for an ad hoc Debug build the login keychain. It has no tests of
//! its own: `slashfs-client`'s tests cover what it wraps, and the app's tests cover the
//! Swift side.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use slashfs_client::SecretStore;
use slashfs_client::agents::AgentError;
use slashfs_client::drives::{DriveError, NameProblem};
use slashfs_client::network::Services;
use slashfs_client::recovery::RecoveryKeyError;
use slashfs_client::sign_in::{self, CancelSignIn, ClerkApp, SignIn, SignInError};
use slashfs_client::workspaces::WorkspaceError;

mod agents;
mod drives;
#[cfg(target_os = "macos")]
mod keychain;
mod workspaces;

pub use agents::{AgentAccess, AgentDriveChoice, AgentDriveInfo, AgentInfo, CreatedAgent};
pub use drives::{DriveInfo, DriveList, MountListener, MountReport, MountState, RecoveryKey};
pub use workspaces::{InvitationInfo, WorkspaceInfo};

uniffi::setup_scaffolding!();

/// The 0G network a build of the app works on. There is no picker: Debug builds use
/// Galileo and Release builds mainnet (ADR-0013).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Network {
    /// 0G-Galileo testnet, for development.
    Galileo,
    /// 0G mainnet, for the alpha.
    Mainnet,
}

impl From<Network> for slashfs_client::Network {
    fn from(network: Network) -> Self {
        match network {
            Network::Galileo => Self::Galileo,
            Network::Mainnet => Self::Mainnet,
        }
    }
}

/// How the app sets up its [`Client`].
#[derive(Debug, Clone, uniffi::Record)]
pub struct ClientConfig {
    /// The network this build works on.
    pub network: Network,
    /// The keychain access group the app's secrets are kept in, from its entitlements. A
    /// Debug build signed ad hoc has none, and keeps them in the login keychain instead.
    pub keychain_access_group: Option<String>,
    /// What the app's Keychain services start with: its bundle ID.
    pub keychain_service_prefix: String,
}

/// Who is signed in.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Account {
    /// The account's name, from its Clerk profile. `None` if the profile has none, or
    /// sign-in couldn't read it.
    pub name: Option<String>,
}

impl From<sign_in::Account> for Account {
    fn from(account: sign_in::Account) -> Self {
        Self { name: account.name }
    }
}

/// Why a call failed. The cases a UI words itself; the detail strings are English for
/// diagnosis, which the app shows only under its own heading for a failure it has no words
/// for.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum ClientError {
    /// The sign-in was cancelled, or none had begun.
    #[error("sign-in was cancelled")]
    SignInCancelled,
    /// Nobody finished signing in in the browser within five minutes. An account that
    /// isn't invited can't finish there, so this is also how its sign-in ends.
    #[error("sign-in timed out")]
    SignInTimedOut,
    /// The browser came back with an error, such as the user declining access.
    #[error("sign-in was declined: {reason}")]
    SignInDeclined {
        /// Clerk's description of the error.
        reason: String,
    },
    /// The name can't be a Drive's name.
    #[error("that can't be a Drive name: {problem:?}")]
    DriveNameInvalid {
        /// What is wrong with it.
        problem: DriveNameProblem,
    },
    /// The user already has a Drive with this name.
    #[error("there is already a Drive with that name")]
    DriveNameTaken,
    /// The account is set up, and this Mac has no Master Key that opens it: the user must
    /// enter their Recovery Key before making a Drive.
    #[error("the account has Drives this Mac can't open without the Recovery Key")]
    NeedsRecoveryKey,
    /// The account is not set up, so a Recovery Key has nothing to open.
    #[error("the account has no Drives to recover")]
    NothingToRecover,
    /// The text is not a Recovery Key, in either form. Nothing was saved.
    #[error("that is not a Recovery Key: {problem:?}")]
    RecoveryKeyInvalid {
        /// What is wrong with it.
        problem: RecoveryKeyProblem,
    },
    /// The Recovery Key is valid but does not open the account: it is another account's.
    /// Nothing was saved.
    #[error("the Recovery Key does not open the account's Drives")]
    WrongRecoveryKey,
    /// The name can't be an Agent's name.
    #[error("that can't be an Agent name: {problem:?}")]
    AgentNameInvalid {
        /// What is wrong with it.
        problem: DriveNameProblem,
    },
    /// No Drive was chosen for a new Agent.
    #[error("an Agent needs at least one Drive")]
    AgentNeedsDrives,
    /// The Drives chosen for a new Agent are in more than one Workspace; an Agent belongs
    /// to one.
    #[error("an Agent's Drives must all be in one Workspace")]
    AgentDrivesInSeveralWorkspaces,
    /// The name can't be a Workspace's name.
    #[error("that can't be a Workspace name: {problem:?}")]
    WorkspaceNameInvalid {
        /// What is wrong with it.
        problem: DriveNameProblem,
    },
    /// The account may not make shared Workspaces yet, as in the alpha.
    #[error("shared Workspaces are not open yet")]
    WorkspacesOff,
    /// The account is no Admin of the Workspace, so it can't invite Members or make Agents.
    #[error("only the Workspace's Admins can do this")]
    NotAdmin,
    /// The email address has as many invitations waiting as it may keep.
    #[error("this email address has too many invitations waiting")]
    TooManyInvitations,
    /// There is no such invitation for the account any more, as when it was declined on
    /// another Mac.
    #[error("there is no invitation to this Workspace for you")]
    InvitationNotFound,
    /// The account hasn't set slashfs up yet, so it can't join a Workspace.
    #[error("slashfs isn't set up for this account yet")]
    AccountNotSetUp,
    /// Anything else, such as the network or the Keychain failing.
    #[error("{detail}")]
    Failed {
        /// The whole error chain, in English.
        detail: String,
    },
}

/// What is wrong with a Drive name, for the app to word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DriveNameProblem {
    /// It has no characters.
    Empty,
    /// It is longer than 64 characters.
    TooLong,
    /// It has a `/`.
    Slash,
    /// It starts with `.`.
    LeadingDot,
    /// It starts or ends with a space.
    EdgeSpace,
    /// It has a control character, such as a tab.
    ControlCharacter,
}

/// What is wrong with text entered as a Recovery Key, for the app to word. Positions and
/// counts are of words for the 24 words, and of characters without dashes for the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RecoveryKeyProblem {
    /// It reads as words, but not 24 of them.
    WordCount {
        /// How many words it has.
        found: u32,
    },
    /// A word is not a Recovery Key word.
    UnknownWord {
        /// Which word, counted from 1.
        position: u32,
    },
    /// Every word is a Recovery Key word, but they don't fit together: one is mistyped.
    WordsDontFit,
    /// It reads as a code, but not one of 56 characters.
    CodeLength {
        /// How many characters it has.
        found: u32,
    },
    /// A character can't be in a code.
    CodeCharacter {
        /// Which character, counted from 1.
        position: u32,
    },
    /// The code's checksum doesn't match: a character is mistyped.
    CodeChecksum,
}

impl From<RecoveryKeyError> for RecoveryKeyProblem {
    fn from(error: RecoveryKeyError) -> Self {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        match error {
            RecoveryKeyError::WordCount { found } => Self::WordCount {
                found: count(found),
            },
            RecoveryKeyError::UnknownWord { position } => Self::UnknownWord {
                position: count(position),
            },
            RecoveryKeyError::WordsDontFit => Self::WordsDontFit,
            RecoveryKeyError::CodeLength { found } => Self::CodeLength {
                found: count(found),
            },
            RecoveryKeyError::CodeCharacter { position } => Self::CodeCharacter {
                position: count(position),
            },
            RecoveryKeyError::CodeChecksum => Self::CodeChecksum,
        }
    }
}

impl From<NameProblem> for DriveNameProblem {
    fn from(problem: NameProblem) -> Self {
        match problem {
            NameProblem::Empty => Self::Empty,
            NameProblem::TooLong => Self::TooLong,
            NameProblem::Slash => Self::Slash,
            NameProblem::LeadingDot => Self::LeadingDot,
            NameProblem::EdgeSpace => Self::EdgeSpace,
            NameProblem::ControlCharacter => Self::ControlCharacter,
        }
    }
}

impl From<anyhow::Error> for ClientError {
    fn from(error: anyhow::Error) -> Self {
        if let Some(drive) = error.downcast_ref::<DriveError>() {
            return match drive {
                // The app opens Drives by ID, never by name.
                DriveError::NameInSeveralWorkspaces { .. } => Self::Failed {
                    detail: format!("{error:#}"),
                },
                DriveError::InvalidName { problem, .. } => Self::DriveNameInvalid {
                    problem: (*problem).into(),
                },
                DriveError::NameTaken(_) => Self::DriveNameTaken,
                DriveError::NeedsRecoveryKey { .. } => Self::NeedsRecoveryKey,
                DriveError::NothingToRecover => Self::NothingToRecover,
                DriveError::WrongRecoveryKey => Self::WrongRecoveryKey,
            };
        }
        match error.downcast_ref::<AgentError>() {
            Some(AgentError::InvalidName { problem, .. }) => {
                return Self::AgentNameInvalid {
                    problem: (*problem).into(),
                };
            }
            Some(AgentError::NoDrives) => return Self::AgentNeedsDrives,
            Some(AgentError::SeveralWorkspaces) => return Self::AgentDrivesInSeveralWorkspaces,
            _ => {}
        }
        match error.downcast_ref::<WorkspaceError>() {
            Some(WorkspaceError::InvalidName { problem, .. }) => {
                return Self::WorkspaceNameInvalid {
                    problem: (*problem).into(),
                };
            }
            Some(WorkspaceError::WorkspacesOff) => return Self::WorkspacesOff,
            Some(WorkspaceError::NotAdmin) => return Self::NotAdmin,
            Some(WorkspaceError::TooManyInvitations) => return Self::TooManyInvitations,
            Some(WorkspaceError::NoSuchInvitation) => return Self::InvitationNotFound,
            Some(WorkspaceError::AccountNotSetUp) => return Self::AccountNotSetUp,
            Some(WorkspaceError::NoSuchWorkspace) | None => {}
        }
        if let Some(problem) = error.downcast_ref::<RecoveryKeyError>() {
            return Self::RecoveryKeyInvalid {
                problem: (*problem).into(),
            };
        }
        Self::Failed {
            detail: format!("{error:#}"),
        }
    }
}

impl From<SignInError> for ClientError {
    fn from(error: SignInError) -> Self {
        match error {
            SignInError::Cancelled => Self::SignInCancelled,
            SignInError::TimedOut => Self::SignInTimedOut,
            SignInError::Declined(reason) => Self::SignInDeclined { reason },
            SignInError::Failed(error) => error.into(),
        }
    }
}

/// A sign-in that has begun.
struct BegunSignIn {
    /// Tells this sign-in from a later one.
    id: u64,
    stage: Stage,
}

enum Stage {
    /// Listening, with nobody waiting for it yet.
    Begun(SignIn),
    /// [`Client::finish_sign_in`] is waiting for it.
    Waiting(CancelSignIn),
}

impl BegunSignIn {
    /// Stops the sign-in: a begun one stops listening at once, a waiting one within a
    /// moment.
    fn cancel(self) {
        match self.stage {
            Stage::Begun(sign_in) => drop(sign_in),
            Stage::Waiting(cancel) => cancel.cancel(),
        }
    }
}

/// The slashfs Client, as the app sees it.
#[derive(uniffi::Object)]
pub struct Client {
    app: ClerkApp,
    secrets: Arc<dyn SecretStore>,
    drives: Arc<drives::DriveState>,
    sign_in: Mutex<Option<BegunSignIn>>,
    next_sign_in_id: AtomicU64,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

#[uniffi::export]
impl Client {
    /// A Client for `config`'s network, keeping its secrets in the app's keychain access
    /// group. It reads nothing yet.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the network's services aren't set up in this
    /// build, or the platform has no secret store or mount adapter.
    #[uniffi::constructor]
    pub fn new(config: ClientConfig) -> Result<Arc<Self>, ClientError> {
        let network = config.network.into();
        let services = Services::for_network(network)?;
        let secrets = secret_store(config)?;
        let drives =
            drives::DriveState::new(network, services.clerk.clone(), Arc::clone(&secrets))?;
        Ok(Arc::new(Self {
            app: services.clerk,
            drives: Arc::new(drives),
            secrets,
            sign_in: Mutex::default(),
            next_sign_in_id: AtomicU64::default(),
        }))
    }

    /// Who is signed in on this Mac, if anyone. It reads only the Keychain.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the Keychain can't be read.
    pub async fn account(&self) -> Result<Option<Account>, ClientError> {
        let app = self.app.clone();
        let secrets = Arc::clone(&self.secrets);
        let account = on_thread(move || sign_in::account(&app, secrets.as_ref())).await??;
        Ok(account.map(Account::from))
    }

    /// Begins signing in: listens for the browser, and returns Clerk's sign-in page for
    /// the app to open in the default browser. A sign-in already running is cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if it can't listen for the browser.
    pub async fn begin_sign_in(&self) -> Result<String, ClientError> {
        let sign_in = SignIn::start(&self.app)?;
        let url = sign_in.url().to_owned();
        let id = self.next_sign_in_id.fetch_add(1, Ordering::Relaxed);
        let earlier = self.begun().replace(BegunSignIn {
            id,
            stage: Stage::Begun(sign_in),
        });
        if let Some(earlier) = earlier {
            earlier.cancel();
        }
        Ok(url)
    }

    /// Waits for the user to finish the begun sign-in in the browser, keeps the session in
    /// the Keychain, and returns who signed in. Nothing is left listening when it returns.
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::SignInCancelled`] if [`Client::cancel_sign_in`] stops it or no
    /// sign-in has begun, [`ClientError::SignInTimedOut`] after five minutes,
    /// [`ClientError::SignInDeclined`] if the browser comes back with an error, and
    /// [`ClientError::Failed`] for anything else.
    pub async fn finish_sign_in(&self) -> Result<Account, ClientError> {
        let (id, sign_in) = {
            let mut begun = self.begun();
            match begun.take() {
                Some(BegunSignIn {
                    id,
                    stage: Stage::Begun(sign_in),
                }) => {
                    *begun = Some(BegunSignIn {
                        id,
                        stage: Stage::Waiting(sign_in.canceller()),
                    });
                    (id, sign_in)
                }
                other => {
                    *begun = other;
                    return Err(ClientError::SignInCancelled);
                }
            }
        };
        let secrets = Arc::clone(&self.secrets);
        let finished = on_thread(move || sign_in.finish(secrets.as_ref())).await;
        {
            let mut begun = self.begun();
            if begun.as_ref().is_some_and(|b| b.id == id) {
                *begun = None;
            }
        }
        Ok(finished??.into())
    }

    /// Stops the sign-in that has begun, if any. Its [`Client::finish_sign_in`] returns
    /// [`ClientError::SignInCancelled`].
    pub fn cancel_sign_in(&self) {
        let begun = self.begun().take();
        if let Some(begun) = begun {
            begun.cancel();
        }
    }

    /// Signs this Mac out: cancels any sign-in, forgets the Coordinator and 0G connections, and
    /// deletes the session from the Keychain. The Master Key stays, so signing back in
    /// needs no Recovery Key. Drives still mounted can't upload after this, so unmount
    /// them first ([`Client::unmount_all`]).
    ///
    /// # Errors
    ///
    /// Returns [`ClientError::Failed`] if the Keychain can't be written.
    pub async fn sign_out(&self) -> Result<(), ClientError> {
        self.cancel_sign_in();
        self.drives.disconnect();
        let app = self.app.clone();
        let secrets = Arc::clone(&self.secrets);
        on_thread(move || sign_in::sign_out(&app, secrets.as_ref())).await??;
        Ok(())
    }
}

impl Client {
    fn begun(&self) -> MutexGuard<'_, Option<BegunSignIn>> {
        self.sign_in.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(target_os = "macos")]
fn secret_store(config: ClientConfig) -> Result<Arc<dyn SecretStore>, ClientError> {
    Ok(Arc::new(keychain::AppKeychain::new(
        config.keychain_access_group,
        config.keychain_service_prefix,
    )))
}

#[cfg(not(target_os = "macos"))]
fn secret_store(_config: ClientConfig) -> Result<Arc<dyn SecretStore>, ClientError> {
    Err(ClientError::Failed {
        detail: "this platform has no secret store yet".to_string(),
    })
}

/// Runs blocking `work` on a thread of its own, and waits for it without blocking the
/// caller. Swift polls the future; no Rust runtime is involved.
async fn on_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ClientError> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("slashfs-client".to_string())
        .spawn(move || {
            // The caller has gone if this fails, so nobody wants the result.
            let _ = sender.send(work());
        })
        .map_err(anyhow::Error::from)?;
    receiver.await.map_err(|_| ClientError::Failed {
        detail: "the call stopped before it finished".to_string(),
    })
}
