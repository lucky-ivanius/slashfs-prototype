//! The Writer Lease holder ID a Client keeps for each Drive across restarts (ADR-0012).
//!
//! A mount usually claims the Writer Lease as a new, random holder (ADR-0011). A Client
//! that restarts by itself after a crash claims it with [`kept_holder`] instead, so it gets
//! back the lease its killed run held and mounts read-write at once. The ID lives in the
//! [`SecretStore`] under [`SecretKind::LeaseHolder`], since together with the session it
//! can move the Drive's Head.

use anyhow::{Context, Result};
use slashfs_core::lease::LeaseHolder;

use crate::hex;
use crate::secrets::{SecretKind, SecretStore};

/// The holder ID this device keeps for Drive `drive_id`, made and kept the first time it
/// is asked for.
///
/// # Errors
///
/// Returns an error if the store can't be read or written.
pub fn kept_holder(secrets: &dyn SecretStore, drive_id: &[u8; 32]) -> Result<LeaseHolder> {
    let account = hex(drive_id);
    if let Some(bytes) = secrets
        .load(SecretKind::LeaseHolder, &account)
        .context("reading the Writer Lease holder ID")?
        && let Ok(bytes) = <[u8; 32]>::try_from(bytes)
    {
        return Ok(LeaseHolder::from_bytes(bytes));
    }
    // None yet, or a damaged one, which only costs the lease it held.
    let holder = LeaseHolder::generate();
    secrets
        .save(SecretKind::LeaseHolder, &account, holder.as_bytes())
        .context("keeping the Writer Lease holder ID")?;
    Ok(holder)
}
