//! Mounting at login: the platform's way to start the Client whenever the user logs in
//! (SPEC §5.7).
//!
//! On macOS the app registers its own executable as an `SMAppService.agent` job
//! (ADR-0013), which is Swift API that no Rust code calls, so the app has its own
//! `LoginItem` protocol in SlashfsKit and doesn't use this trait. The CLI never starts at
//! login.

use anyhow::Result;

/// The platform's registration that starts the Client at every login.
pub trait LoginItem: Send + Sync {
    /// Whether the Client starts at login now.
    ///
    /// # Errors
    ///
    /// Returns an error if the platform can't be asked.
    fn is_registered(&self) -> Result<bool>;

    /// Starts the Client at every login from now on.
    ///
    /// # Errors
    ///
    /// Returns an error if the platform refuses.
    fn register(&self) -> Result<()>;

    /// Stops starting the Client at login.
    ///
    /// # Errors
    ///
    /// Returns an error if the platform refuses.
    fn unregister(&self) -> Result<()>;
}
