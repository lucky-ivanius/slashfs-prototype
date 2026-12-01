//! `slashfs-client` for the macOS app, through UniFFI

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Network {
    Galileo,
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

#[derive(Debug, Clone, uniffi::Record)]
pub struct ClientConfig {
    pub network: Network,
    /// `None` for an ad hoc Debug build, which keeps its secrets in the login keychain
    pub keychain_access_group: Option<String>,
    pub keychain_service_prefix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Account {
    pub name: Option<String>,
}

impl From<sign_in::Account> for Account {
    fn from(account: sign_in::Account) -> Self {
        Self { name: account.name }
    }
}

/// Why a call failed. The detail strings are English, for diagnosis only
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum ClientError {
    #[error("sign-in was cancelled")]
    SignInCancelled,
    /// Nobody finished in the browser within five minutes. An account that isn't invited ends
    /// this way too
    #[error("sign-in timed out")]
    SignInTimedOut,
    #[error("sign-in was declined: {reason}")]
    SignInDeclined { reason: String },
    #[error("that can't be a Drive name: {problem:?}")]
    DriveNameInvalid { problem: DriveNameProblem },
    #[error("there is already a Drive with that name")]
    DriveNameTaken,
    #[error("the account has Drives this Mac can't open without the Recovery Key")]
    NeedsRecoveryKey,
    #[error("the account has no Drives to recover")]
    NothingToRecover,
    #[error("that is not a Recovery Key: {problem:?}")]
    RecoveryKeyInvalid { problem: RecoveryKeyProblem },
    #[error("the Recovery Key does not open the account's Drives")]
    WrongRecoveryKey,
    #[error("that can't be an Agent name: {problem:?}")]
    AgentNameInvalid { problem: DriveNameProblem },
    #[error("an Agent needs at least one Drive")]
    AgentNeedsDrives,
    #[error("an Agent's Drives must all be in one Workspace")]
    AgentDrivesInSeveralWorkspaces,
    #[error("that can't be a Workspace name: {problem:?}")]
    WorkspaceNameInvalid { problem: DriveNameProblem },
    #[error("shared Workspaces are not open yet")]
    WorkspacesOff,
    #[error("only the Workspace's Admins can do this")]
    NotAdmin,
    #[error("{detail}")]
    Failed { detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DriveNameProblem {
    Empty,
    TooLong,
    Slash,
    LeadingDot,
    EdgeSpace,
    ControlCharacter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RecoveryKeyProblem {
    WordCount { found: u32 },
    UnknownWord { position: u32 },
    WordsDontFit,
    CodeLength { found: u32 },
    CodeCharacter { position: u32 },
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

struct BegunSignIn {
    id: u64,
    stage: Stage,
}

enum Stage {
    Begun(SignIn),
    Waiting(CancelSignIn),
}

impl BegunSignIn {
    fn cancel(self) {
        match self.stage {
            Stage::Begun(sign_in) => drop(sign_in),
            Stage::Waiting(cancel) => cancel.cancel(),
        }
    }
}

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

    pub async fn account(&self) -> Result<Option<Account>, ClientError> {
        let app = self.app.clone();
        let secrets = Arc::clone(&self.secrets);
        let account = on_thread(move || sign_in::account(&app, secrets.as_ref())).await??;
        Ok(account.map(Account::from))
    }

    /// Listens for the browser and returns Clerk's sign-in page to open. Cancels any sign-in
    /// already running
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

    /// Waits for the user to finish the begun sign-in, then keeps the session in the Keychain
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

    pub fn cancel_sign_in(&self) {
        let begun = self.begun().take();
        if let Some(begun) = begun {
            begun.cancel();
        }
    }

    /// Deletes the session and keeps the Master Key. Mounted Drives can't upload after this, so
    /// unmount them first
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

/// Runs blocking `work` on a thread of its own. Swift polls the future, no Rust runtime runs it
async fn on_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ClientError> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("slashfs-client".to_string())
        .spawn(move || {
            let _ = sender.send(work());
        })
        .map_err(anyhow::Error::from)?;
    receiver.await.map_err(|_| ClientError::Failed {
        detail: "the call stopped before it finished".to_string(),
    })
}
