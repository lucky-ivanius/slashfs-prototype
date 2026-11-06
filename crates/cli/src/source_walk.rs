//! Reads a real directory into an in-memory [`SourceDir`] for seeding.
//!
//! This is the only place the CLI touches the local filesystem, and it only *reads*
//! (SPEC §1: slashfs never writes Drive content to disk). Symlinks are not followed, so a
//! seed cannot escape the directory it was pointed at.

use std::path::Path;

use anyhow::{Context, Result};

use slashfs_core::{SourceDir, SourceEntry};

/// Reads the directory at `path` into a [`SourceDir`].
///
/// # Errors
///
/// Returns an error if `path` is not a readable directory, or any entry cannot be read.
pub fn read_dir(path: &Path) -> Result<SourceDir> {
    let meta =
        std::fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    anyhow::ensure!(meta.is_dir(), "{} is not a directory", path.display());
    read_dir_inner(path)
}

fn read_dir_inner(path: &Path) -> Result<SourceDir> {
    let mut dir = SourceDir::new();
    let entries = std::fs::read_dir(path).with_context(|| format!("reading {}", path.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("reading an entry in {}", path.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|n| anyhow::anyhow!("non-UTF-8 file name: {:?}", n))?;
        let child = entry.path();
        // Do not follow symlinks: use symlink_metadata and skip links.
        let meta = std::fs::symlink_metadata(&child)
            .with_context(|| format!("reading {}", child.display()))?;
        if meta.file_type().is_symlink() {
            eprintln!("slashfs: skipping symlink {}", child.display());
            continue;
        }
        if meta.is_dir() {
            dir.insert_dir(name, read_dir_inner(&child)?);
        } else if meta.is_file() {
            let bytes =
                std::fs::read(&child).with_context(|| format!("reading {}", child.display()))?;
            dir.insert_file(name, bytes);
        }
        // Anything else (sockets, fifos, devices) is skipped.
    }
    Ok(dir)
}

/// Counts the files in a source tree, for a friendly `seed` summary.
pub fn file_count(dir: &SourceDir) -> usize {
    dir.iter()
        .map(|(_, e)| match e {
            SourceEntry::File(_) => 1,
            SourceEntry::Dir(sub) => file_count(sub),
        })
        .sum()
}

/// Reads every file back from `drive` as of `head` and checks it matches the source byte
/// for byte.
///
/// # Errors
///
/// Returns an error on the first file that is missing, unreadable, or does not match.
pub fn verify_round_trip(
    store: &impl slashfs_core::Storage,
    drive: &slashfs_core::Drive,
    head: slashfs_core::Head,
    source: &SourceDir,
) -> Result<()> {
    let mut paths = Vec::new();
    collect_files(source, String::new(), &mut paths);
    for (path, want) in paths {
        let got = slashfs_core::cat(store, drive, head, &path)
            .with_context(|| format!("reading {path} back"))?;
        anyhow::ensure!(got == *want, "{path} did not round-trip byte-identical");
    }
    Ok(())
}

/// Collects `(path, bytes)` for every file in the tree, paths slash-joined.
fn collect_files<'a>(dir: &'a SourceDir, prefix: String, out: &mut Vec<(String, &'a Vec<u8>)>) {
    for (name, entry) in dir.iter() {
        let path = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        match entry {
            SourceEntry::File(bytes) => out.push((path, bytes)),
            SourceEntry::Dir(sub) => collect_files(sub, path, out),
        }
    }
}
