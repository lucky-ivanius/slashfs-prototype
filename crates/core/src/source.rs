//! An in-memory description of a folder to seed (SPEC §5.5).
//!
//! The engine seeds a [`SourceDir`], a plain tree of named files and sub-folders already
//! read into RAM. Keeping the engine's input in memory, rather than having it walk the
//! disk itself, keeps `core` free of filesystem knowledge (SPEC §4.1) and lets tests seed
//! a tree without touching disk. The CLI is what reads a real directory into a
//! `SourceDir`.

use std::collections::BTreeMap;

/// A file or sub-folder inside a [`SourceDir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEntry {
    /// A file and its bytes.
    File(Vec<u8>),
    /// A sub-folder.
    Dir(SourceDir),
}

/// A folder to seed: its children keyed by name, sorted for a deterministic Commit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceDir {
    children: BTreeMap<String, SourceEntry>,
}

impl SourceDir {
    /// Creates an empty folder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds or replaces a file by name.
    pub fn insert_file(&mut self, name: impl Into<String>, bytes: impl Into<Vec<u8>>) {
        self.children
            .insert(name.into(), SourceEntry::File(bytes.into()));
    }

    /// Adds or replaces a sub-folder by name.
    pub fn insert_dir(&mut self, name: impl Into<String>, dir: SourceDir) {
        self.children.insert(name.into(), SourceEntry::Dir(dir));
    }

    /// Iterates the children in name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &SourceEntry)> {
        self.children.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Whether the folder has no children.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }
}
