use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::hex;

/// Small, non-secret records a Client keeps between runs
pub trait RecordStore: Send + Sync {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>>;

    fn save(&self, name: &str, record: &[u8]) -> Result<()>;

    /// Deleting a record that isn't there succeeds
    fn delete(&self, name: &str) -> Result<()>;
}

#[derive(Debug, Clone)]
pub struct DirRecords {
    dir: PathBuf,
}

impl DirRecords {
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

#[derive(Serialize, Deserialize)]
struct PendingNote {
    pending_bytes: u64,
}

fn pending_record(drive_id: &[u8; 32]) -> String {
    format!("{}.pending", hex(drive_id))
}

/// The Pending bytes a mount of the Drive began to quit with and never Committed, if any.
/// Deletes the record, so each loss is reported once
pub fn take_lost_pending(records: &dyn RecordStore, drive_id: &[u8; 32]) -> Result<Option<u64>> {
    let name = pending_record(drive_id);
    let Some(bytes) = records.load(&name)? else {
        return Ok(None);
    };
    records.delete(&name)?;
    Ok(Some(
        serde_json::from_slice::<PendingNote>(&bytes).map_or(0, |n| n.pending_bytes),
    ))
}

pub(crate) fn note_pending(
    records: &dyn RecordStore,
    drive_id: &[u8; 32],
    pending_bytes: u64,
) -> Result<()> {
    let note = serde_json::to_vec(&PendingNote { pending_bytes })?;
    records.save(&pending_record(drive_id), &note)
}

pub(crate) fn clear_pending(records: &dyn RecordStore, drive_id: &[u8; 32]) -> Result<()> {
    records.delete(&pending_record(drive_id))
}
