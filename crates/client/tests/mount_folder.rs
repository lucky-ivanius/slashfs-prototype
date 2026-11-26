//! Where each Drive mounts (ADR-0021): under its account, then its Workspace, then its Drive
//! ID, so two Drives with one name, or two accounts on one Mac, never share a folder.

use std::path::Path;
use std::sync::Arc;

use slashfs_client::agents;
use slashfs_client::drives::{self, NamedDrive};
use slashfs_client::mount::drive_folder;
use slashfs_client::testing::{FakeDirectory, MemorySecrets};
use slashfs_client::workspaces;
use slashfs_core::coordinator::DriveAccess;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn a_personal_drive_and_a_shared_drive_with_one_name_mount_in_two_folders() {
    let alice = FakeDirectory::for_user("user_alice");
    let keys = Arc::new(MemorySecrets::default()).master_keys();
    let personal = drives::init(&alice, &keys, "Docs").unwrap();
    let acme = workspaces::create(&alice, &keys, "Acme").unwrap();
    // A Member's Drive of that name, as when another Member made it before adding Alice.
    let mut shared = drives::create(&alice, &keys, &acme.id, "Notes").unwrap();
    shared.name = "Docs".into();

    let personal_folder = drive_folder(&personal).unwrap();
    let shared_folder = drive_folder(&shared).unwrap();

    assert_eq!(
        personal_folder,
        Path::new("user_alice/workspaces/user_alice").join(hex(&personal.drive.id))
    );
    assert_eq!(
        shared_folder,
        Path::new("user_alice/workspaces")
            .join(&acme.id)
            .join(hex(&shared.drive.id))
    );
}

#[test]
fn an_agents_drive_mounts_under_its_agent_id() {
    let admin = FakeDirectory::for_user("user_alice");
    let keys = Arc::new(MemorySecrets::default()).master_keys();
    let notes = drives::init(&admin, &keys, "Notes").unwrap();
    let made = agents::create(
        &admin,
        &keys,
        "CI sandbox",
        &[(notes.drive.id, DriveAccess::ReadOnly)],
    )
    .unwrap();
    let sandbox = admin.as_agent(made.token.api_key());

    let opened = agents::open(&sandbox, &made.token, "Notes").unwrap();

    assert_eq!(
        drive_folder(&opened).unwrap(),
        Path::new(&format!("agent_{}", hex(&made.agent.id)))
            .join("workspaces/user_alice")
            .join(hex(&notes.drive.id))
    );
}

#[test]
fn an_id_that_isnt_one_folder_name_is_refused() {
    let alice = FakeDirectory::for_user("user_alice");
    let keys = Arc::new(MemorySecrets::default()).master_keys();
    let drive = drives::init(&alice, &keys, "Docs").unwrap();

    // A Coordinator could send any Workspace ID; none may climb out of ~/slashfs.
    for bad in ["..", "../etc", "org/x", "", "org x", "org\0"] {
        let planted = NamedDrive {
            workspace_id: bad.to_string(),
            ..drive.clone()
        };
        assert!(drive_folder(&planted).is_err(), "{bad:?}");
    }
    let planted = NamedDrive {
        account_id: "../user_alice".into(),
        ..drive
    };
    assert!(drive_folder(&planted).is_err());
}
