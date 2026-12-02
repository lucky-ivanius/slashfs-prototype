//! Seeding a Drive: Committing a local folder as its whole content

use std::path::Path;

use anyhow::{Context, Result};
use slashfs_core::{Drive, Head, SourceDir, SourceEntry, Storage};

use crate::drives::{DriveHeads, HeadDirectory, NamedDrive};

/// How far [`seed_drive`] has got, in the order it gets there
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedProgress {
    /// Committing the folder's files, `files` of them
    Committing { files: usize },
    /// Reading every file back to check it round-trips
    Verifying,
}

/// Commits `source` as the whole content of `target`, checks that every file reads back
/// byte-identical, then moves the Head. A writer who Committed meanwhile is merged with path by
/// path. Returns the new Head
///
/// # Errors
///
/// Fails if a Commit fails, a file does not round-trip, or the Head can't be moved
pub fn seed_drive<S: Storage>(
    store: &S,
    directory: &dyn HeadDirectory,
    target: &NamedDrive,
    source: &SourceDir,
    mut progress: impl FnMut(SeedProgress),
) -> Result<Head> {
    let start = target.head;
    progress(SeedProgress::Committing {
        files: file_count(source),
    });
    let head = slashfs_core::seed(store, &target.drive, source, start)?;

    progress(SeedProgress::Verifying);
    verify_round_trip(store, &target.drive, head, source)?;

    slashfs_core::land(
        store,
        &target.drive,
        &DriveHeads::new(directory, target.opener.clone()),
        start,
        head,
    )
    .with_context(|| format!("moving the Head of Drive {}", target.hex_id()))
}

/// Every file `dir` holds, in all its folders, as its slash-separated path and its size in
/// bytes, sorted by path. It is what [`seed_drive`] would Commit
#[must_use]
pub fn files(dir: &SourceDir) -> Vec<(String, u64)> {
    let mut paths = Vec::new();
    collect_files(dir, String::new(), &mut paths);
    let mut files: Vec<(String, u64)> = paths
        .into_iter()
        .map(|(path, bytes)| (path, bytes.len() as u64))
        .collect();
    files.sort();
    files
}

/// Reads the folder at `path` into RAM for seeding. Symlinks are skipped, each passed to
/// `skipped_symlink` as it is met, and special files are skipped without a word
///
/// # Errors
///
/// Fails if `path` is not a folder, a file or folder can't be read, or a name is not UTF-8
pub fn read_folder(path: &Path, mut skipped_symlink: impl FnMut(&Path)) -> Result<SourceDir> {
    let meta =
        std::fs::symlink_metadata(path).with_context(|| format!("reading {}", path.display()))?;
    anyhow::ensure!(meta.is_dir(), "{} is not a directory", path.display());
    read_folder_inner(path, &mut skipped_symlink)
}

fn read_folder_inner(path: &Path, skipped_symlink: &mut dyn FnMut(&Path)) -> Result<SourceDir> {
    let mut dir = SourceDir::new();
    let entries = std::fs::read_dir(path).with_context(|| format!("reading {}", path.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("reading an entry in {}", path.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|n| anyhow::anyhow!("non-UTF-8 file name: {n:?}"))?;
        let child = entry.path();
        let meta = std::fs::symlink_metadata(&child)
            .with_context(|| format!("reading {}", child.display()))?;
        if meta.file_type().is_symlink() {
            skipped_symlink(&child);
            continue;
        }
        if meta.is_dir() {
            dir.insert_dir(name, read_folder_inner(&child, skipped_symlink)?);
        } else if meta.is_file() {
            let bytes =
                std::fs::read(&child).with_context(|| format!("reading {}", child.display()))?;
            dir.insert_file(name, bytes);
        }
    }
    Ok(dir)
}

/// How many files `dir` holds, in all its folders
#[must_use]
pub fn file_count(dir: &SourceDir) -> usize {
    dir.iter()
        .map(|(_, e)| match e {
            SourceEntry::File(_) => 1,
            SourceEntry::Dir(sub) => file_count(sub),
        })
        .sum()
}

/// Reads every file of `source` back from `drive` at `head`, and fails if one can't be read back
/// or reads back different
fn verify_round_trip(
    store: &impl Storage,
    drive: &Drive,
    head: Head,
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
