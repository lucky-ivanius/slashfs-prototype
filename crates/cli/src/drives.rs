use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use slashfs_client::Network;
use slashfs_client::agents::{self, AgentConnection, AgentError};
use slashfs_client::keys::MasterKeys;
#[cfg(target_os = "linux")]
use slashfs_client::linux as platform;
#[cfg(target_os = "macos")]
use slashfs_client::macos as platform;
use slashfs_client::mount;
use slashfs_client::network::{Access, Services};
use slashfs_client::reference::{self, Kind};
use slashfs_client::seed::{self, SeedProgress};
use slashfs_client::sign_in::SignedIn;
use slashfs_client::workspaces::Workspace;
use slashfs_core::Head;
use slashfs_core::coordinator::DriveAccess;

pub use slashfs_client::drives::{CoordinatorDirectory, NamedDrive, recover};

use crate::signed_in;
use crate::status::{self, human_bytes};
use crate::ui::{self, say};

/// Signs in as the account, refusing while an Agent token is set
pub fn signed_in(network: Network) -> Result<(CoordinatorDirectory, MasterKeys)> {
    slashfs_client::drives::signed_in(network, signed_in::account()?)
}

/// Checks that `drive`, and `workspace` if given, could name a Drive and a Workspace at all,
/// without the network
pub fn check_references(workspace: Option<&str>, drive: &str) -> Result<()> {
    reference::check(Kind::Drive, drive)?;
    check_workspace(workspace)
}

fn check_workspace(workspace: Option<&str>) -> Result<()> {
    if let Some(workspace) = workspace {
        reference::check(Kind::Workspace, workspace)?;
    }
    Ok(())
}

/// Prints the Drives of the Workspace, or the Agent's Drives, one row each: ID, Slug and name
pub fn list(network: Network, workspace: Option<&str>) -> Result<()> {
    check_workspace(workspace)?;
    let drives = match signed_in::resolve()? {
        SignedIn::Agent(token) => {
            let connection = AgentConnection::connect(&Services::for_network(network)?, &token)?;
            let all = agents::drives(&connection, &token)
                .with_context(|| format!("signing in to {} as an Agent", network.label()))?;
            let mut drives = agent_drives_in(all, workspace)?;
            drives.sort_by(|a, b| a.name.cmp(&b.name));
            if drives.is_empty() {
                say!("slashfs: this Agent has no Drives on {}.", network.label());
            }
            drives
        }
        SignedIn::Account(secrets) => {
            let (directory, keys) = slashfs_client::drives::signed_in(network, secrets)?;
            let listed = slashfs_client::drives::list_in(&directory, &keys, workspace)?;
            if listed.drives.is_empty() {
                say!(
                    "slashfs: {} has no Drives on {} yet. Make one with `slashfs drives create \
                     <name>`.",
                    describe_workspace(&listed.workspace),
                    network.label()
                );
            }
            listed.drives
        }
    };
    if drives.is_empty() {
        return Ok(());
    }
    let rows: Vec<[String; 3]> = drives
        .iter()
        .map(|d| {
            [
                d.hex_id(),
                d.slug().unwrap_or_else(|| "-".into()),
                d.name.clone(),
            ]
        })
        .collect();
    print(&table(["ID", "SLUG", "NAME"], &rows))
}

/// An Agent's Drives are all in one Workspace, which `workspace` may name only by its ID
fn agent_drives_in(all: Vec<NamedDrive>, workspace: Option<&str>) -> Result<Vec<NamedDrive>> {
    let Some(wanted) = workspace else {
        return Ok(all);
    };
    if let Some(first) = all.first()
        && !all.iter().any(|d| d.workspace_id == wanted)
    {
        return Err(AgentError::OtherWorkspace {
            wanted: wanted.to_string(),
            actual: first.workspace_id.clone(),
        }
        .into());
    }
    Ok(all)
}

fn describe_workspace(workspace: &Workspace) -> String {
    if workspace.personal {
        return "your personal Workspace".to_string();
    }
    match (&workspace.name, workspace.slug()) {
        (Some(name), Some(slug)) => format!("Workspace {name:?} ({slug})"),
        (Some(name), None) => format!("Workspace {name:?} ({})", workspace.id),
        (None, _) => format!("Workspace {}", workspace.id),
    }
}

/// `rows` under `header`, in columns two spaces apart, the last one unpadded
fn table<const N: usize>(header: [&str; N], rows: &[[String; N]]) -> String {
    let header = header.map(str::to_string);
    let mut widths = [0; N];
    for row in std::iter::once(&header).chain(rows) {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in std::iter::once(&header).chain(rows) {
        for (i, cell) in row.iter().enumerate() {
            out.push_str(cell);
            if i + 1 < N {
                out.push_str(&" ".repeat(widths[i] - cell.chars().count() + 2));
            }
        }
        out.push('\n');
    }
    out
}

/// One `Key: value` line each, the values lined up
fn key_values(lines: &[(&str, String)]) -> String {
    let width = lines
        .iter()
        .map(|(key, _)| key.len() + 2)
        .max()
        .unwrap_or(0);
    lines
        .iter()
        .map(|(key, value)| format!("{:<width$}{value}\n", format!("{key}:")))
        .collect()
}

fn print(text: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(())
}

/// Prints the Drive's ID, Slug, name, Workspace, Head, last Commit and where it is mounted here
pub fn get(network: Network, workspace: Option<&str>, drive: &str) -> Result<()> {
    check_references(workspace, drive)?;
    let (_, target, _) = signed_in::open_drive(network, workspace, drive)?;
    let (last_commit, mounted) = mounted_here(&target.drive.id);

    let mut lines = vec![
        ("ID", target.hex_id()),
        (
            "Slug",
            target
                .slug()
                .unwrap_or_else(|| "none; name it by its ID".into()),
        ),
        ("Name", target.name.clone()),
        ("Workspace", workspace_of(&target)),
    ];
    if target.access == DriveAccess::ReadOnly {
        lines.push(("Access", "read-only; this Agent may only read it".into()));
    }
    lines.push(("Head", describe_head(target.head)));
    lines.push(("Last Commit", last_commit));
    lines.push(("Mounted", mounted));
    print(&key_values(&lines))
}

fn workspace_of(drive: &NamedDrive) -> String {
    if drive.workspace_id == drive.account_id {
        format!("personal ({})", drive.workspace_id)
    } else {
        drive.workspace_id.clone()
    }
}

fn describe_head(head: Option<Head>) -> String {
    match head {
        Some(Head { root }) => format!(
            "0G tx {}, offset {}, {} bytes",
            root.tx_seq.0, root.offset, root.length
        ),
        None => "none; nothing is Committed yet".to_string(),
    }
}

/// The last Commit and the mountpoint, worded, of the Drive's mount on this device. Not being
/// able to tell is no error
fn mounted_here(drive_id: &[u8; 32]) -> (String, String) {
    let found = platform::mount_env().and_then(|env| mount::mounted_here(&env, drive_id));
    match found {
        Ok(Some((mounted, status))) => (
            match &status.last_commit {
                Some(commit) => status::last_commit(commit, SystemTime::now()),
                None => "none since it was mounted here".to_string(),
            },
            mounted.mountpoint.display().to_string(),
        ),
        Ok(None) => (
            "not known; it isn't mounted on this device".to_string(),
            "not on this device".to_string(),
        ),
        Err(e) => (
            "not known; this device's mounts can't be read".to_string(),
            format!("not known; this device's mounts can't be read ({e:#})"),
        ),
    }
}

/// Makes a Drive in the Workspace, and on a first device the Master Key too, and prints its
/// ID and Slug
pub fn create(network: Network, workspace: Option<&str>, name: &str) -> Result<()> {
    slashfs_client::drives::check_name(name)?;
    check_workspace(workspace)?;
    let (directory, keys) = signed_in(network)?;
    let made = slashfs_client::drives::create_in(&directory, &keys, workspace, name)?;

    print(&key_values(&[
        ("ID", made.hex_id()),
        (
            "Slug",
            made.slug()
                .unwrap_or_else(|| "none; name it by its ID".into()),
        ),
    ]))?;
    say!(
        "slashfs: made Drive {:?} on {}. Mount it with `{}`.",
        made.name,
        network.label(),
        mount_command(&made, workspace)
    );
    Ok(())
}

/// Commits the folder `dir` as the whole content of the Drive, and checks it reads back. A
/// dry run only says what it would Commit
pub fn seed(
    network: Network,
    workspace: Option<&str>,
    drive: &str,
    dir: &Path,
    dry_run: bool,
) -> Result<()> {
    check_references(workspace, drive)?;
    let source = seed::read_folder(dir, |symlink| {
        say!("slashfs: skipping symlink {}", symlink.display());
    })?;
    let secrets = signed_in::account()?;
    let (directory, keys) = slashfs_client::drives::signed_in(network, Arc::clone(&secrets))?;
    let target = slashfs_client::drives::open(&directory, &keys, workspace, drive)?;
    let name = &target.name;
    let reference = drive_reference(&target);
    let count = seed::file_count(&source);

    if dry_run {
        let files = seed::files(&source);
        let total: u64 = files.iter().map(|(_, bytes)| bytes).sum();
        let rows: Vec<[String; 2]> = files
            .iter()
            .map(|(path, bytes)| [human_bytes(*bytes), path.clone()])
            .collect();
        if !rows.is_empty() {
            print(&table(["SIZE", "PATH"], &rows))?;
        }
        let replacing = if target.head.is_some() {
            ", replacing all it has"
        } else {
            ""
        };
        say!(
            "slashfs: a seed would Commit {count} file(s), {}, to Drive {name:?} \
             ({reference}){replacing}. This was a dry run: nothing was Committed.",
            human_bytes(total),
        );
        return Ok(());
    }

    if target.head.is_some() {
        let question = format!(
            "Drive {name:?} ({reference}) has content. Replace all of it with the {count} \
             file(s) in {}?",
            dir.display()
        );
        if !ui::confirm(&question)? {
            bail!("left Drive {name:?} as it was; pass -y to replace its content without asking");
        }
    }

    let store = slashfs_client::network::connect(network, Access::Write(secrets))?;
    seed::seed_drive(
        &store,
        &directory,
        &target,
        &source,
        |progress| match progress {
            SeedProgress::Committing { files } => {
                say!("slashfs: committing {files} file(s) to Drive {name:?}...");
            }
            SeedProgress::Verifying => say!("slashfs: reading every file back to verify..."),
        },
    )?;

    say!(
        "slashfs: seeded and verified {count} file(s) in Drive {name:?} on {}. Mount it with \
         `{}`.",
        network.label(),
        mount_command(&target, workspace)
    );
    Ok(())
}

/// How to name the Drive on the command line: its Slug, or its ID when it has none
fn drive_reference(drive: &NamedDrive) -> String {
    drive.slug().unwrap_or_else(|| drive.hex_id())
}

/// The `slashfs mount` command line that mounts `drive`. A Slug outside the personal Workspace
/// is looked up in the Workspace `-w` names, which [`check_workspace`] made sure is a plain word
fn mount_command(drive: &NamedDrive, workspace: Option<&str>) -> String {
    let reference = drive_reference(drive);
    match workspace {
        Some(workspace) if drive.slug().is_some() && drive.workspace_id != drive.account_id => {
            format!("slashfs -w {workspace} mount {reference}")
        }
        _ => format!("slashfs mount {reference}"),
    }
}

#[cfg(test)]
mod tests {
    use slashfs_core::manifest::Location;
    use slashfs_core::storage::TxSeq;

    use super::*;

    #[test]
    fn a_table_lines_its_columns_up_and_leaves_the_last_unpadded() {
        let rows = [
            [
                "ab12".to_string(),
                "my-docs".to_string(),
                "My Docs".to_string(),
            ],
            ["cd34".to_string(), "-".to_string(), "日本語".to_string()],
        ];

        let shown = table(["ID", "SLUG", "NAME"], &rows);

        assert_eq!(
            shown,
            "ID    SLUG     NAME\n\
             ab12  my-docs  My Docs\n\
             cd34  -        日本語\n"
        );
    }

    #[test]
    fn key_values_line_the_values_up_after_the_longest_key() {
        let shown = key_values(&[("ID", "ab12".into()), ("Last Commit", "none".into())]);

        assert_eq!(shown, "ID:          ab12\nLast Commit: none\n");
    }

    #[test]
    fn a_head_is_shown_as_its_0g_transaction() {
        let head = Head {
            root: Location {
                tx_seq: TxSeq(42),
                offset: 256,
                length: 1_500,
            },
        };

        assert_eq!(
            describe_head(Some(head)),
            "0G tx 42, offset 256, 1500 bytes"
        );
        assert_eq!(describe_head(None), "none; nothing is Committed yet");
    }
}
