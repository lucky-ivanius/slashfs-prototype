//! What every slashfs Client does beyond the engine (SPEC §4.1, ADR-0013). The `slashfs`
//! CLI and the macOS app are both front ends over this crate.
//!
//! - [`sign_in`] signs the user in with Clerk in the system browser, and hands out the
//!   access token every Relayer call carries, refreshed when it is about to expire.
//! - [`drives`] creates, lists, opens and recovers the user's Drives by name, through the
//!   Relayer, with the Master Key kept by [`keys`].
//! - [`network`] says which Relayer and Clerk app each 0G network uses, and connects to 0G.
//!
//! Every platform-specific piece sits behind a trait the front end implements. Secrets (the
//! sign-in session and the Master Key) go to a [`secrets::SecretStore`], such as the macOS
//! Keychain. The crate has no terminal output and no platform types in its API.
//!
//! [`testing`] has in-memory stand-ins for the Relayer and the secret store.

pub mod drives;
pub mod keys;
pub mod network;
pub mod secrets;
pub mod sign_in;
pub mod testing;

pub use network::Network;
pub use secrets::{SecretKind, SecretStore};
