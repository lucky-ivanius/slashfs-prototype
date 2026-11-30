//! What every slashfs Client does beyond the engine (SPEC §4.1, ADR-0013). The `slashfs`
//! CLI and the macOS app are both front ends over this crate.
//!
//! - [`sign_in`] signs the user in with Clerk in the system browser, and hands out the
//!   access token every Coordinator call carries, refreshed when it is about to expire.
//! - [`drives`] sets up the account's personal Workspace, and creates, lists, opens and
//!   recovers its Drives by name, through the Coordinator, with the Master Key kept by
//!   [`keys`]. Setting up shows nothing about the Recovery Key: [`recovery`] writes the
//!   Master Key out as one only when the user asks, and says when to remind them to copy
//!   it, which counts the devices [`devices`] records.
//! - [`mount`] mounts a Drive and unmounts it once nothing is Pending, and reports each
//!   mount's state as a [`mount::DriveStatus`] and [`mount::MountEvent`]s. Several mounts,
//!   on this device or others, may write to one Drive at once (SPEC §5.6). [`records`]
//!   keeps the lost-Pending record.
//! - [`workspaces`] makes shared Workspaces, which are Clerk Organizations, and adds their
//!   Members, whose Macs open the Workspace Key sealed to each of them (ADR-0016).
//! - [`agents`] makes, lists and removes an Admin's Agents, and, in an Agent's sandbox,
//!   signs in with the Agent token and opens the Agent's Drives (ADR-0018).
//! - [`generations`] makes a Drive's next Drive Key Generation once someone lost access to
//!   it, and opens the newest one, which a mount follows through Live Sync (ADR-0017).
//! - [`network`] says which Coordinator and Clerk app each 0G network uses, and connects to 0G.
//!
//! Every platform-specific piece sits behind a trait the front end, [`macos`] or `linux`,
//! supplies: secrets go to a [`secrets::SecretStore`], such as the macOS Keychain; Drives
//! mount through a [`mount::MountAdapter`], loopback NFS on macOS and FUSE on Linux; memory
//! pressure comes from a [`memory::MemoryPressureSignal`]; and starting at login is a
//! [`login::LoginItem`]. The crate has no terminal output, no platform types in its API,
//! and no English for a UI to show: front ends word the status and events themselves.
//!
//! [`testing`] has in-memory stand-ins for the Coordinator, the stores and the mount adapter.

pub mod agents;
pub mod devices;
pub mod drives;
pub mod generations;
pub mod keys;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod login;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod memory;
pub mod mount;
pub mod network;
pub mod records;
pub mod recovery;
pub mod secrets;
pub mod sign_in;
pub mod testing;
pub mod workspaces;

pub use network::Network;
pub use secrets::{SecretKind, SecretStore};

/// `bytes` in lowercase hex.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            // Writing to a String can't fail.
            let _ = write!(out, "{b:02x}");
            out
        })
}
