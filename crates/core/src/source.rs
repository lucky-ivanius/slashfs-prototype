use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEntry {
    File(Vec<u8>),
    Dir(SourceDir),
}

/// A folder to seed, already read into RAM, its children sorted by name for a deterministic Commit
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceDir {
    children: BTreeMap<String, SourceEntry>,
}

impl SourceDir {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_file(&mut self, name: impl Into<String>, bytes: impl Into<Vec<u8>>) {
        self.children
            .insert(name.into(), SourceEntry::File(bytes.into()));
    }

    pub fn insert_dir(&mut self, name: impl Into<String>, dir: SourceDir) {
        self.children.insert(name.into(), SourceEntry::Dir(dir));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &SourceEntry)> {
        self.children.iter().map(|(k, v)| (k.as_str(), v))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }
}
