//! Small, non-secret records a Client keeps between runs, behind [`RecordStore`], and the
//! one it keeps now: the lost-Pending record (SPEC §5.7).
//!
//! A mount that begins to quit with something Pending notes how many bytes are at stake.
//! It deletes the note once they are Committed, or once the user chose to discard them. If
//! the Commit fails, runs out of time, or the Client is killed first, the note is still
//! there at the next start, and [`take_lost_pending`] says how much was lost on that Drive.
//! A record holds a byte count, and is named after the Drive's ID, which is public in every
//! Pack's 0G tag (SPEC §8). It never holds Drive content or a name (SPEC §10).

use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::hex;

/// Where a Client keeps small records between runs.
pub trait RecordStore: Send + Sync {
    /// The record called `name`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns an error if the record exists but can't be read.
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>>;

    /// Keeps `record` as the record called `name`, replacing any earlier one.
    ///
    /// # Errors
    ///
    /// Returns an error if the record can't be written.
    fn save(&self, name: &str, record: &[u8]) -> Result<()>;

    /// Deletes the record called `name`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns an error if the record exists but can't be deleted.
    fn delete(&self, name: &str) -> Result<()>;
}

/// Records as files in one folder, made when the first record is kept.
#[derive(Debug, Clone)]
pub struct DirRecords {
    dir: PathBuf,
}

impl DirRecords {
    /// Records in `dir`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
}

impl RecordStore for DirRecords {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let path = self.dir.join(name);
        match std::fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn save(&self, name: &str, record: &[u8]) -> Result<()> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("making {}", self.dir.display()))?;
        let path = self.dir.join(name);
        std::fs::write(&path, record).with_context(|| format!("writing {}", path.display()))
    }

    fn delete(&self, name: &str) -> Result<()> {
        let path = self.dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("deleting {}", path.display())),
        }
    }
}

/// What a lost-Pending record holds.
#[derive(Serialize, Deserialize)]
struct PendingNote {
    /// The Pending bytes of file content when the mount began to quit.
    pending_bytes: u64,
}

/// The name of Drive `drive_id`'s lost-Pending record.
fn pending_record(drive_id: &[u8; 32]) -> String {
    format!("{}.pending", hex(drive_id))
}

/// The Pending bytes of file content that a mount of Drive `drive_id` began to quit with
/// and never Committed, if one did (0 when only names or folders changed). Deletes the
/// record, so each loss is told once.
///
/// # Errors
///
/// Returns an error if the record exists but can't be read or deleted.
pub fn take_lost_pending(records: &dyn RecordStore, drive_id: &[u8; 32]) -> Result<Option<u64>> {
    let name = pending_record(drive_id);
    let Some(bytes) = records.load(&name)? else {
        return Ok(None);
    };
    records.delete(&name)?;
    // A damaged record still says that something was lost.
    Ok(Some(
        serde_json::from_slice::<PendingNote>(&bytes).map_or(0, |n| n.pending_bytes),
    ))
}

/// Notes that a mount of Drive `drive_id` began to quit with `pending_bytes` Pending.
pub(crate) fn note_pending(
    records: &dyn RecordStore,
    drive_id: &[u8; 32],
    pending_bytes: u64,
) -> Result<()> {
    let note = serde_json::to_vec(&PendingNote { pending_bytes })?;
    records.save(&pending_record(drive_id), &note)
}

/// Deletes Drive `drive_id`'s lost-Pending record: nothing is at stake any more.
pub(crate) fn clear_pending(records: &dyn RecordStore, drive_id: &[u8; 32]) -> Result<()> {
    records.delete(&pending_record(drive_id))
}
