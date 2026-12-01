use std::collections::HashSet;

use super::DirEntry;

pub const APPLEDOUBLE_PREFIX: &str = "._";

/// Leaves out each `._<name>` AppleDouble file whose `<name>` is listed too, keeping the
/// order. Orphans stay, because macOS lists and removes them before removing a folder
pub fn without_attached_appledouble(entries: Vec<DirEntry>) -> impl Iterator<Item = DirEntry> {
    let hidden: Vec<bool> = {
        let names: HashSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        entries
            .iter()
            .map(|e| {
                e.name
                    .strip_prefix(APPLEDOUBLE_PREFIX)
                    .is_some_and(|owner| names.contains(owner))
            })
            .collect()
    };
    entries
        .into_iter()
        .zip(hidden)
        .filter_map(|(entry, hidden)| (!hidden).then_some(entry))
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::view::{Attr, NodeKind};

    fn entry(id: u64, name: &str) -> DirEntry {
        DirEntry {
            name: name.to_string(),
            attr: Attr {
                id,
                kind: NodeKind::File,
                size: 0,
                mtime: SystemTime::UNIX_EPOCH,
            },
        }
    }

    #[test]
    fn a_listing_hides_the_appledouble_file_of_an_entry_beside_it_and_keeps_orphans() {
        let entries = vec![
            entry(2, "a.txt"),
            entry(3, "._a.txt"),
            entry(4, "._gone"),
            entry(5, "b"),
        ];

        let names: Vec<String> = without_attached_appledouble(entries)
            .map(|e| e.name)
            .collect();

        assert_eq!(names, ["a.txt", "._gone", "b"]);
    }
}
