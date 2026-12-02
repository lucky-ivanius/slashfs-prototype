//! Naming a Drive by its ID, a unique prefix of its ID, or its Slug, and the Slugs `create_in`
//! keeps unique within a Workspace

use std::sync::Arc;

use slashfs_client::agents::{self, AgentDirectory, AgentError, AgentToken};
use slashfs_client::drives::{self, DriveError, NamedDrive};
use slashfs_client::keys::MasterKeys;
use slashfs_client::reference::{Kind, ReferenceError};
use slashfs_client::testing::{FakeDirectory, MemorySecrets, TEST_USER};
use slashfs_client::workspaces::{self, Workspace};
use slashfs_core::coordinator::{DriveAccess, DriveRecord};
use slashfs_core::crypto::{DriveKey, KeyBinding, MasterKey};

fn new_device() -> MasterKeys {
    Arc::new(MemorySecrets::default()).master_keys()
}

/// Lowercase hex, written out here rather than with the client's own helper
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

fn reference_error(err: &anyhow::Error) -> &ReferenceError {
    err.downcast_ref::<ReferenceError>()
        .unwrap_or_else(|| panic!("a ReferenceError: {err:#}"))
}

fn drive_error(err: &anyhow::Error) -> &DriveError {
    err.downcast_ref::<DriveError>()
        .unwrap_or_else(|| panic!("a DriveError: {err:#}"))
}

/// An account set up on this device, with a personal Drive "My Docs"
struct Account {
    directory: FakeDirectory,
    keys: MasterKeys,
    docs: NamedDrive,
}

impl Account {
    fn new() -> Self {
        let (directory, keys) = (FakeDirectory::default(), new_device());
        let docs = drives::create_in(&directory, &keys, None, "My Docs").unwrap();
        Self {
            directory,
            keys,
            docs,
        }
    }

    fn open(&self, workspace: Option<&str>, drive: &str) -> anyhow::Result<NamedDrive> {
        drives::open(&self.directory, &self.keys, workspace, drive)
    }

    fn make(&self, workspace: Option<&str>, name: &str) -> anyhow::Result<NamedDrive> {
        drives::create_in(&self.directory, &self.keys, workspace, name)
    }

    /// A shared Workspace "Acme" with a Drive "Plans" in it
    fn acme(&self) -> (Workspace, NamedDrive) {
        let acme = workspaces::create(&self.directory, &self.keys, "Acme").unwrap();
        let plans = self.make(Some(&acme.id), "Plans").unwrap();
        (acme, plans)
    }

    /// Puts a Drive with the ID `drive_id` in the personal Workspace, its Drive Key wrapped
    /// under the Workspace Key as the client wraps it, so it opens
    fn plant_opening(&self, drive_id: [u8; 32], name: &str) {
        let master = self.keys.load(TEST_USER).unwrap().expect("a Master Key");
        let personal = self
            .directory
            .workspaces()
            .into_iter()
            .find(|w| w.personal)
            .expect("a personal Workspace");
        let workspace_key = master
            .unwrap_workspace_key(TEST_USER, personal.key.as_deref().expect("a key"))
            .unwrap();
        let at = KeyBinding {
            workspace_id: TEST_USER,
            generation: 1,
        };
        let wrapped_key = workspace_key
            .wrap_drive_key(&at, &drive_id, &DriveKey::generate(), name)
            .unwrap();
        let real = self.directory.drives()[0].clone();
        self.directory.plant(DriveRecord {
            drive_id,
            wrapped_key,
            head: None,
            ..real
        });
    }
}

#[test]
fn a_drive_opens_by_its_whole_id() {
    let account = Account::new();

    let opened = account.open(None, &hex(&account.docs.drive.id)).unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
}

#[test]
fn a_drive_opens_by_the_first_8_characters_of_its_id() {
    let account = Account::new();
    account.make(None, "Photos").unwrap();

    let opened = account
        .open(None, &hex(&account.docs.drive.id)[..8])
        .unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
}

#[test]
fn a_drive_opens_by_a_longer_prefix_of_its_id() {
    let account = Account::new();
    account.make(None, "Photos").unwrap();

    let opened = account
        .open(None, &hex(&account.docs.drive.id)[..20])
        .unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
}

#[test]
fn a_drive_opens_by_a_prefix_of_its_id_in_uppercase() {
    let account = Account::new();

    let upper = hex(&account.docs.drive.id)[..16].to_ascii_uppercase();
    let opened = account.open(None, &upper).unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
}

#[test]
fn a_drive_opens_by_its_slug_made_from_its_name() {
    let account = Account::new();
    account.make(None, "Photos").unwrap();

    let opened = account.open(None, "my-docs").unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
    assert_eq!(opened.name, "My Docs");
}

#[test]
fn a_7_character_prefix_names_nothing_and_the_error_lists_the_accounts_drive_ids() {
    let account = Account::new();
    let photos = account.make(None, "Photos").unwrap();
    let short = hex(&account.docs.drive.id)[..7].to_string();

    let err = account.open(None, &short).unwrap_err();

    let ReferenceError::NoMatch {
        kind,
        reference,
        candidates,
    } = reference_error(&err)
    else {
        panic!("{err:#}");
    };
    assert_eq!(*kind, Kind::Drive);
    assert_eq!(*reference, short);
    assert_eq!(
        sorted(candidates.clone()),
        sorted(vec![hex(&account.docs.drive.id), hex(&photos.drive.id)])
    );
    assert!(err.to_string().contains("at least 8 characters"), "{err}");
}

#[test]
fn a_slug_is_looked_up_in_the_personal_workspace_without_a_workspace() {
    let account = Account::new();
    let (acme, _) = account.acme();
    account.make(Some(&acme.id), "My Docs").unwrap();

    let opened = account.open(None, "my-docs").unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
    assert_eq!(opened.workspace_id, TEST_USER);
}

#[test]
fn a_shared_workspaces_drive_is_not_found_by_its_slug_without_the_workspace() {
    let account = Account::new();
    account.acme();

    let err = account.open(None, "plans").unwrap_err();

    assert!(
        matches!(
            reference_error(&err),
            ReferenceError::NoMatch { kind: Kind::Drive, reference, .. } if reference == "plans"
        ),
        "{err:#}"
    );
}

#[test]
fn a_shared_workspaces_drive_is_found_by_its_slug_with_the_workspaces_id() {
    let account = Account::new();
    let (acme, plans) = account.acme();

    let opened = account.open(Some(&acme.id), "plans").unwrap();

    assert_eq!(opened.drive.id, plans.drive.id);
}

#[test]
fn a_shared_workspaces_drive_is_found_by_its_slug_with_the_workspaces_slug() {
    let account = Account::new();
    let (_, plans) = account.acme();

    let opened = account.open(Some("acme"), "plans").unwrap();

    assert_eq!(opened.drive.id, plans.drive.id);
}

#[test]
fn the_personal_workspace_is_named_by_the_slug_personal() {
    let account = Account::new();
    let (acme, _) = account.acme();
    account.make(Some(&acme.id), "My Docs").unwrap();

    let opened = account.open(Some("personal"), "my-docs").unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
}

#[test]
fn a_shared_drive_opens_by_its_id_or_a_prefix_without_naming_its_workspace() {
    let account = Account::new();
    let (_, plans) = account.acme();
    let id = hex(&plans.drive.id);

    let by_id = account.open(None, &id).unwrap();
    let by_prefix = account.open(None, &id[..8]).unwrap();

    assert_eq!(by_id.drive.id, plans.drive.id);
    assert_eq!(by_prefix.drive.id, plans.drive.id);
}

#[test]
fn a_workspace_reference_that_names_nothing_is_a_workspace_no_match() {
    let account = Account::new();
    account.acme();

    let err = account.open(Some("globex"), "plans").unwrap_err();

    assert!(
        matches!(
            reference_error(&err),
            ReferenceError::NoMatch { kind: Kind::Workspace, reference, .. } if reference == "globex"
        ),
        "{err:#}"
    );
}

#[test]
fn a_slug_that_is_the_start_of_another_drives_id_is_refused_with_both_ids() {
    let account = Account::new();
    let prefix = hex(&account.docs.drive.id)[..8].to_string();
    let lookalike = account.make(None, &prefix).unwrap();

    let err = account.open(None, &prefix).unwrap_err();

    assert_eq!(
        *reference_error(&err),
        ReferenceError::SlugAndPrefix {
            kind: Kind::Drive,
            reference: prefix,
            slug_id: hex(&lookalike.drive.id),
            prefix_ids: vec![hex(&account.docs.drive.id)],
        }
    );
}

#[test]
fn a_drive_opens_by_its_whole_id_even_when_another_drives_slug_is_that_id() {
    let account = Account::new();
    let id = hex(&account.docs.drive.id);
    account.make(None, &id).unwrap();

    let opened = account.open(None, &id).unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
}

#[test]
fn an_invalid_reference_is_refused_before_the_coordinator_is_asked() {
    // No account is set up here, so asking the Coordinator would fail with "not set up yet"
    let (directory, keys) = (FakeDirectory::default(), new_device());

    for bad in ["../escape", "My Docs", ""] {
        let err = drives::open(&directory, &keys, None, bad).unwrap_err();

        assert_eq!(
            *reference_error(&err),
            ReferenceError::Invalid {
                kind: Kind::Drive,
                reference: bad.into(),
            },
            "{bad:?}"
        );
    }
}

#[test]
fn two_drives_whose_ids_share_a_prefix_are_both_named_when_it_is_given() {
    let account = Account::new();
    let mut first = [0xab; 32];
    let mut second = [0xab; 32];
    first[4] = 0x01;
    second[4] = 0x02;
    account.plant_opening(first, "First");
    account.plant_opening(second, "Second");

    let err = account.open(None, "abababab").unwrap_err();
    let longer = account.open(None, "abababab01").unwrap();

    let ReferenceError::SeveralMatches {
        kind,
        reference,
        ids,
    } = reference_error(&err)
    else {
        panic!("{err:#}");
    };
    assert_eq!(*kind, Kind::Drive);
    assert_eq!(reference, "abababab");
    let rest = "ab".repeat(27);
    assert_eq!(
        sorted(ids.clone()),
        [format!("abababab01{rest}"), format!("abababab02{rest}")]
    );
    assert_eq!(longer.drive.id, first);
}

#[test]
fn nothing_matching_while_some_drives_do_not_open_says_to_enter_the_recovery_key() {
    let account = Account::new();
    let real = account.directory.drives()[0].clone();
    account.directory.plant(DriveRecord {
        drive_id: [9; 32],
        ..real
    });

    let err = account.open(None, "photos").unwrap_err();

    assert!(
        matches!(drive_error(&err), DriveError::NeedsRecoveryKey { .. }),
        "{err:#}"
    );
    assert!(
        matches!(reference_error(&err), ReferenceError::NoMatch { .. }),
        "{err:#}"
    );
    assert!(
        format!("{err:#}").contains("slashfs recovery-key restore"),
        "{err:#}"
    );
}

#[test]
fn a_drive_whose_slug_the_workspace_has_is_refused_with_the_drive_that_has_it() {
    let account = Account::new();

    let err = account.make(None, "my docs!").unwrap_err();

    assert_eq!(
        *drive_error(&err),
        DriveError::SlugTaken {
            slug: "my-docs".into(),
            drive_id: hex(&account.docs.drive.id),
        }
    );
    assert_eq!(account.directory.drives().len(), 1);
}

#[test]
fn a_drive_name_another_workspace_has_is_free() {
    let account = Account::new();
    let (acme, _) = account.acme();

    let made = account.make(Some(&acme.id), "My Docs").unwrap();

    assert_eq!(made.workspace_id, acme.id);
    assert_eq!(made.slug().as_deref(), Some("my-docs"));
}

#[test]
fn a_name_with_no_slug_the_workspace_has_is_refused_as_taken() {
    let account = Account::new();
    account.make(None, "日本語").unwrap();

    let err = account.make(None, "日本語").unwrap_err();

    assert_eq!(*drive_error(&err), DriveError::NameTaken("日本語".into()));
}

#[test]
fn two_different_names_with_no_slug_are_both_made_and_open_by_id() {
    let account = Account::new();

    let japanese = account.make(None, "日本語").unwrap();
    let greek = account.make(None, "Ελληνικά").unwrap();

    assert_eq!(japanese.slug(), None);
    assert_eq!(greek.slug(), None);
    for made in [&japanese, &greek] {
        let opened = account.open(None, &hex(&made.drive.id)).unwrap();
        assert_eq!(opened.name, made.name);
    }
}

#[test]
fn a_made_drive_opens_by_the_id_and_slug_it_reports() {
    let account = Account::new();

    let hex_id = account.docs.hex_id();
    let slug = account.docs.slug().expect("a Slug");

    assert_eq!(hex_id, hex(&account.docs.drive.id));
    assert_eq!(hex_id.len(), 64);
    assert_eq!(slug, "my-docs");
    assert_eq!(
        account.open(None, &hex_id).unwrap().drive.id,
        account.docs.drive.id
    );
    assert_eq!(
        account.open(None, &slug).unwrap().drive.id,
        account.docs.drive.id
    );
}

#[test]
fn the_first_drive_on_a_first_device_makes_the_master_key_and_sets_the_account_up() {
    let (directory, keys) = (FakeDirectory::default(), new_device());

    let made = drives::create_in(&directory, &keys, None, "My Docs").unwrap();

    let master: MasterKey = keys.load(TEST_USER).unwrap().expect("a Master Key");
    assert_eq!(directory.account_key(), Some(master.account_public_key()));
    let workspaces = directory.workspaces();
    assert_eq!(workspaces.len(), 1);
    assert!(workspaces[0].personal);
    assert_eq!(workspaces[0].workspace_id, TEST_USER);
    assert_eq!(made.workspace_id, TEST_USER);
    assert_eq!(directory.drives()[0].drive_id, made.drive.id);
}

#[test]
fn making_a_drive_on_a_device_without_the_master_key_says_to_enter_the_recovery_key() {
    let directory = FakeDirectory::default();
    drives::create_in(&directory, &new_device(), None, "My Docs").unwrap();
    let keys = new_device();

    let err = drives::create_in(&directory, &keys, None, "Photos").unwrap_err();

    assert!(
        matches!(drive_error(&err), DriveError::NeedsRecoveryKey { .. }),
        "{err:#}"
    );
    assert!(
        format!("{err:#}").contains("slashfs recovery-key restore"),
        "{err:#}"
    );
    assert_eq!(keys.load(TEST_USER).unwrap().map(|k| k.to_bytes()), None);
    assert_eq!(directory.drives().len(), 1);
}

#[test]
fn a_drive_is_made_in_the_shared_workspace_named_by_its_id_or_slug() {
    let account = Account::new();
    let (acme, _) = account.acme();

    let by_id = account.make(Some(&acme.id), "Logs").unwrap();
    let by_slug = account.make(Some("acme"), "Notes").unwrap();

    assert_eq!(by_id.workspace_id, acme.id);
    assert_eq!(by_slug.workspace_id, acme.id);
    let records: Vec<_> = account
        .directory
        .drives()
        .into_iter()
        .filter(|d| d.workspace_id == acme.id)
        .map(|d| d.drive_id)
        .collect();
    assert!(records.contains(&by_id.drive.id));
    assert!(records.contains(&by_slug.drive.id));
}

#[test]
fn a_drive_is_made_in_the_personal_workspace_named_personal() {
    let account = Account::new();
    account.acme();

    let made = account.make(Some("personal"), "Photos").unwrap();

    assert_eq!(made.workspace_id, TEST_USER);
}

#[test]
fn list_in_lists_only_the_named_workspaces_drives_sorted_by_name() {
    let account = Account::new();
    let photos = account.make(None, "Photos").unwrap();
    let (acme, plans) = account.acme();

    let personal = drives::list_in(&account.directory, &account.keys, None).unwrap();
    let shared = drives::list_in(&account.directory, &account.keys, Some("acme")).unwrap();

    assert!(personal.workspace.personal);
    let listed: Vec<_> = personal
        .drives
        .iter()
        .map(|d| (d.hex_id(), d.slug(), d.name.clone()))
        .collect();
    assert_eq!(
        listed,
        [
            (
                hex(&account.docs.drive.id),
                Some("my-docs".to_string()),
                "My Docs".to_string()
            ),
            (
                hex(&photos.drive.id),
                Some("photos".to_string()),
                "Photos".to_string()
            ),
        ]
    );
    assert_eq!(shared.workspace.id, acme.id);
    assert_eq!(shared.workspace.slug().as_deref(), Some("acme"));
    let listed: Vec<_> = shared
        .drives
        .iter()
        .map(|d| (d.hex_id(), d.slug(), d.name.clone()))
        .collect();
    assert_eq!(
        listed,
        [(
            hex(&plans.drive.id),
            Some("plans".to_string()),
            "Plans".to_string()
        )]
    );
}

/// An Agent made by the account, with read-write access to `drives`
fn agent(account: &Account, drives: &[&NamedDrive]) -> (AgentToken, impl AgentDirectory + use<>) {
    let choices: Vec<_> = drives
        .iter()
        .map(|d| (d.drive.id, DriveAccess::ReadWrite))
        .collect();
    let made = agents::create(&account.directory, &account.keys, "CI sandbox", &choices).unwrap();
    let token = AgentToken::parse(&made.token.expose()).unwrap();
    let directory = account.directory.as_agent(token.api_key());
    (token, directory)
}

#[test]
fn an_agent_opens_its_drive_by_id_prefix_and_slug() {
    let account = Account::new();
    let photos = account.make(None, "Photos").unwrap();
    let (token, sandbox) = agent(&account, &[&account.docs, &photos]);
    let id = hex(&account.docs.drive.id);

    for reference in [id.as_str(), &id[..8], "my-docs"] {
        let opened = agents::open(&sandbox, &token, None, reference).unwrap();
        assert_eq!(opened.drive.id, account.docs.drive.id, "{reference}");
    }
}

#[test]
fn an_agent_given_its_drives_workspace_id_opens_the_drive() {
    let account = Account::new();
    let (token, sandbox) = agent(&account, &[&account.docs]);

    let opened = agents::open(&sandbox, &token, Some(TEST_USER), "my-docs").unwrap();

    assert_eq!(opened.drive.id, account.docs.drive.id);
}

#[test]
fn an_agent_given_another_workspace_is_told_which_workspace_its_drives_are_in() {
    let account = Account::new();
    let (acme, _) = account.acme();
    let (token, sandbox) = agent(&account, &[&account.docs]);

    let err = agents::open(&sandbox, &token, Some(&acme.id), "my-docs").unwrap_err();

    assert_eq!(
        err.downcast_ref::<AgentError>(),
        Some(&AgentError::OtherWorkspace {
            wanted: acme.id,
            actual: TEST_USER.into(),
        })
    );
}

#[test]
fn an_agent_naming_a_drive_it_cant_use_gets_no_match_with_its_own_drive_ids() {
    let account = Account::new();
    account.make(None, "Photos").unwrap();
    let (token, sandbox) = agent(&account, &[&account.docs]);

    let err = agents::open(&sandbox, &token, None, "photos").unwrap_err();

    assert_eq!(
        *reference_error(&err),
        ReferenceError::NoMatch {
            kind: Kind::Drive,
            reference: "photos".into(),
            candidates: vec![hex(&account.docs.drive.id)],
        }
    );
}

#[test]
fn an_agent_with_an_invalid_reference_is_refused_before_the_coordinator_is_asked() {
    let account = Account::new();
    let made = agents::create(
        &account.directory,
        &account.keys,
        "CI sandbox",
        &[(account.docs.drive.id, DriveAccess::ReadWrite)],
    )
    .unwrap();
    agents::remove(&account.directory, TEST_USER, &made.agent.id).unwrap();
    // The Coordinator now refuses this token, so asking it would fail another way
    let token = AgentToken::parse(&made.token.expose()).unwrap();
    let sandbox = account.directory.as_agent(token.api_key());

    let err = agents::open(&sandbox, &token, None, "../escape").unwrap_err();

    assert_eq!(
        *reference_error(&err),
        ReferenceError::Invalid {
            kind: Kind::Drive,
            reference: "../escape".into(),
        }
    );
}
