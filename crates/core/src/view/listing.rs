//! What a folder listing shows of a folder's entries (ADR-0010), the same for every mount
//! adapter: the macOS NFS mount and the Linux FUSE mount list a Drive alike.

use std::collections::HashSet;

use super::DirEntry;

/// The prefix macOS gives the AppleDouble file that holds another file's extended
/// attributes on a file system without them, such as NFSv3.
pub const APPLEDOUBLE_PREFIX: &str = "._";

/// A folder's entries without the AppleDouble files of entries listed next to them.
///
/// macOS keeps each file's extended attributes (Finder tags, `com.apple.provenance`) in a
/// `._<name>` file beside it, and opens it by name, so it is stored like any other file
/// (SPEC §5.5). On a local disk those attributes are invisible, and tools expect that: a
/// `git clone` would see a `._` file for every file it wrote as untracked, on the Mac and
/// on any Linux sandbox mounting the same Drive. So a listing leaves out each `._<name>`
/// whose `<name>` it lists. An orphan stays listed, because before the kernel removes a
/// folder it lists it and removes the orphans it finds. The entries keep their order.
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
