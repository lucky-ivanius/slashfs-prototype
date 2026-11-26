//! Making, opening and recovering Drives by name, against the in-memory Coordinator and secret
//! store.

use std::sync::Arc;

use anyhow::Result;
use slashfs_client::drives::{
    DriveDirectory, DriveError, NameProblem, check_name, init, list, open, open_by_id, recover,
};
use slashfs_client::keys::MasterKeys;
use slashfs_client::recovery::{self, RecoveryKey, RecoveryKeyError};
use slashfs_client::testing::{FakeDirectory, MemorySecrets, TEST_USER};
use slashfs_core::Head;
use slashfs_core::coordinator::DriveRecord;
use slashfs_core::crypto::{KeyBinding, MasterKey, WorkspaceKey};
use slashfs_core::manifest::Location;
use slashfs_core::storage::TxSeq;

/// The Master Keys of a Mac that has none yet.
fn new_mac() -> MasterKeys {
    Arc::new(MemorySecrets::default()).master_keys()
}

/// The Master Key `keys` keeps for the account [`FakeDirectory::default`] signs in as.
fn stored(keys: &MasterKeys) -> Option<[u8; 32]> {
    keys.load(TEST_USER).unwrap().map(|key| key.to_bytes())
}

/// The Recovery Key of the Master Key `keys` keeps for [`TEST_USER`].
fn recovery_key_of(keys: &MasterKeys) -> RecoveryKey {
    RecoveryKey::of(&keys.load(TEST_USER).unwrap().expect("a Master Key"))
}

fn head(tx_seq: u64) -> Head {
    Head {
        root: Location {
            tx_seq: TxSeq(tx_seq),
            offset: 0,
            length: 120,
        },
    }
}

fn message(result: Result<impl std::fmt::Debug>) -> String {
    format!("{:#}", result.unwrap_err())
}

/// Where the personal Workspace of [`TEST_USER`] keeps its keys, at its first generation.
const PERSONAL: KeyBinding<'static> = KeyBinding {
    workspace_id: TEST_USER,
    generation: 1,
};

/// The Workspace Key of `directory`'s personal Workspace, unwrapped with `master`.
fn workspace_key(directory: &FakeDirectory, master: &MasterKey) -> WorkspaceKey {
    let workspaces = directory.workspaces();
    master
        .unwrap_workspace_key(TEST_USER, workspaces[0].key.as_deref().expect("a key"))
        .expect("the Master Key opens the personal Workspace")
}

#[test]
fn a_new_account_gets_its_key_pair_a_personal_workspace_and_a_first_drive_in_it() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());

    let made = init(&directory, &keys, "Drive").unwrap();

    let master = MasterKey::from_bytes(stored(&keys).unwrap());
    assert_eq!(directory.account_key(), Some(master.account_public_key()));
    let workspaces = directory.workspaces();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].workspace_id, TEST_USER);
    assert!(workspaces[0].personal);
    assert_eq!(workspaces[0].generation, 1);
    let drive = &directory.drives()[0];
    assert_eq!(drive.workspace_id, TEST_USER);
    assert_eq!(drive.generation, 1);
    let unwrapped = workspace_key(&directory, &master)
        .unwrap_drive_key(&PERSONAL, &drive.drive_id, &drive.wrapped_key)
        .unwrap();
    assert_eq!(
        unwrapped.key.to_bytes(),
        made.drive.keys.newest().to_bytes()
    );
    assert_eq!(unwrapped.name, "Drive");
}

#[test]
fn a_drive_key_the_coordinator_hands_out_for_another_drive_does_not_open() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    let made = init(&directory, &keys, "Drive").unwrap();
    let real = directory.drives()[0].clone();
    // The same wrapped key, passed off as another Drive's, and as a Drive of another
    // Workspace.
    directory.plant(DriveRecord {
        drive_id: [9; 32],
        ..real.clone()
    });
    directory.plant(DriveRecord {
        workspace_id: "user_mallory".to_string(),
        ..real
    });

    let listed = list(&directory, &keys).unwrap();

    let ids: Vec<_> = listed.drives.iter().map(|d| d.drive.id).collect();
    assert_eq!(ids, vec![made.drive.id]);
    assert_eq!(listed.unopened, 2);
    assert!(open_by_id(&directory, &keys, &[9; 32]).is_err());
}

#[test]
fn a_mac_that_sets_up_an_account_another_mac_set_up_first_is_told_to_recover() {
    // Two Macs set up a new account at once, each with a Master Key of its own. The other
    // Mac's public key reached the Coordinator first.
    let directory = FakeDirectory::default();
    let other = MasterKey::generate().account_public_key();
    directory.set_account_key(&other).unwrap();

    let keys = new_mac();

    let error = drive_error(init(&directory, &keys, "Drive"));

    assert!(
        matches!(error, DriveError::NeedsRecoveryKey { .. }),
        "{error:?}"
    );
    // The Master Key it made opens nothing, so it isn't kept, or shown as a Recovery Key.
    assert_eq!(stored(&keys), None);
    assert_eq!(recovery::recovery_key(&directory, &keys).unwrap(), None);
    assert_eq!(directory.account_key(), Some(other));
    assert!(directory.workspaces().is_empty());
    assert!(directory.drives().is_empty());
}

#[test]
fn init_with_a_master_key_that_does_not_open_the_workspace_says_to_recover() {
    let directory = FakeDirectory::default();
    init(&directory, &new_mac(), "Drive").unwrap();
    let keys = new_mac();
    keys.save(TEST_USER, &MasterKey::generate()).unwrap();

    let error = drive_error(init(&directory, &keys, "Photos"));

    assert!(
        matches!(error, DriveError::NeedsRecoveryKey { .. }),
        "{error:?}"
    );
    assert_eq!(directory.drives().len(), 1);
}

#[test]
fn the_first_init_keeps_a_new_master_key_and_shows_nothing() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());

    let made = init(&directory, &keys, "Drive").unwrap();

    assert!(stored(&keys).is_some(), "the Master Key is stored");
    assert_eq!(made.name, "Drive");
    assert_eq!(made.head, None);
    let drives = directory.drives();
    assert_eq!(drives.len(), 1);
    assert_eq!(drives[0].drive_id, made.drive.id);
    assert_eq!(drives[0].head, None);
}

#[test]
fn a_second_account_on_the_same_mac_gets_its_own_master_key() {
    let keys = new_mac();
    let alice = FakeDirectory::for_user("user_alice");
    let bob = FakeDirectory::for_user("user_bob");
    init(&alice, &keys, "Drive").unwrap();

    init(&bob, &keys, "Drive").unwrap();

    let alices_key = keys.load("user_alice").unwrap().unwrap();
    let bobs_key = keys.load("user_bob").unwrap().unwrap();
    assert_ne!(alices_key.to_bytes(), bobs_key.to_bytes());
    let bobs_workspace = &bob.workspaces()[0];
    assert!(
        alices_key
            .unwrap_workspace_key("user_bob", bobs_workspace.key.as_deref().unwrap())
            .is_err()
    );
    assert_eq!(
        open(&alice, &keys, "Drive").unwrap().drive.id,
        alice.drives()[0].drive_id
    );
}

#[test]
fn a_later_init_makes_another_drive_under_the_same_master_key() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    init(&directory, &keys, "Drive").unwrap();
    let master = stored(&keys);

    init(&directory, &keys, "Photos").unwrap();

    assert_eq!(stored(&keys), master);
    assert_eq!(directory.workspaces().len(), 1);
    assert_eq!(directory.drives().len(), 2);
    assert_ne!(
        directory.drives()[0].drive_id,
        directory.drives()[1].drive_id
    );
}

#[test]
fn the_coordinator_gets_the_keys_and_the_drive_name_only_wrapped() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());

    let made = init(&directory, &keys, "Tax returns").unwrap();

    let master = MasterKey::from_bytes(stored(&keys).unwrap());
    let workspace = workspace_key(&directory, &master);
    let sent = [
        directory.drives()[0].wrapped_key.clone(),
        directory.workspaces()[0].key.clone().unwrap(),
    ]
    .concat();
    let contains = |needle: &[u8]| sent.windows(needle.len()).any(|w| w == needle);
    assert!(!contains(&made.drive.keys.newest().to_bytes()));
    assert!(!contains(&workspace.to_bytes()));
    assert!(!contains(&master.to_bytes()));
    assert!(!contains(b"Tax returns"));
}

#[test]
fn init_refuses_a_name_the_user_already_has() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    init(&directory, &keys, "Drive").unwrap();

    let err = message(init(&directory, &keys, "Drive"));

    assert!(
        err.contains("already have a Drive named \"Drive\""),
        "{err}"
    );
    assert_eq!(directory.drives().len(), 1);
}

#[test]
fn names_that_cannot_be_a_folder_under_slashfs_are_refused() {
    for bad in [
        "",
        "a/b",
        ".hidden",
        "..",
        " padded",
        "tab\there",
        &"x".repeat(65),
    ] {
        assert!(check_name(bad).is_err(), "{bad:?} was accepted");
    }
    for good in ["Drive", "Photos 2026", "Überweisungen", &"x".repeat(64)] {
        assert!(check_name(good).is_ok(), "{good:?} was refused");
    }
}

#[test]
fn init_on_a_mac_without_the_accounts_master_key_says_to_recover_and_changes_nothing() {
    let directory = FakeDirectory::default();
    init(&directory, &new_mac(), "Drive").unwrap();
    let new_mac = new_mac();

    let err = message(init(&directory, &new_mac, "Photos"));

    assert!(err.contains("slashfs recover"), "{err}");
    assert_eq!(stored(&new_mac), None);
    assert_eq!(directory.drives().len(), 1);
}

#[test]
fn if_making_the_first_drive_fails_the_retry_makes_it_in_the_same_workspace() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    *directory.failing_creates.lock().unwrap() = 1;
    assert!(init(&directory, &keys, "Drive").is_err());
    let workspaces = directory.workspaces();

    init(&directory, &keys, "Drive").unwrap();

    assert_eq!(directory.workspaces(), workspaces);
    assert_eq!(directory.drives().len(), 1);
}

#[test]
fn if_making_the_first_drive_fails_the_retry_keeps_the_same_master_key() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    *directory.failing_creates.lock().unwrap() = 1;
    assert!(init(&directory, &keys, "Drive").is_err());
    let master = stored(&keys).expect("kept before the account was set up");

    init(&directory, &keys, "Drive").unwrap();

    assert_eq!(stored(&keys), Some(master));
}

#[test]
fn open_finds_a_drive_by_name_with_its_key_and_head() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    init(&directory, &keys, "Drive").unwrap();
    let photos = init(&directory, &keys, "Photos").unwrap();
    directory.move_behind_the_clients_back(&photos.drive.id, head(42));

    let opened = open(&directory, &keys, "Photos").unwrap();

    assert_eq!(opened.drive.id, photos.drive.id);
    assert_eq!(
        opened.drive.keys.newest().to_bytes(),
        photos.drive.keys.newest().to_bytes()
    );
    assert_eq!(opened.head, Some(head(42)));
}

#[test]
fn open_by_id_finds_a_drive_with_its_name_key_and_head() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    init(&directory, &keys, "Drive").unwrap();
    let photos = init(&directory, &keys, "Photos").unwrap();
    directory.move_behind_the_clients_back(&photos.drive.id, head(7));

    let opened = open_by_id(&directory, &keys, &photos.drive.id).unwrap();

    assert_eq!(opened.name, "Photos");
    assert_eq!(
        opened.drive.keys.newest().to_bytes(),
        photos.drive.keys.newest().to_bytes()
    );
    assert_eq!(opened.head, Some(head(7)));
}

#[test]
fn opening_an_id_the_account_does_not_have_says_so() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    init(&directory, &keys, "Drive").unwrap();

    let err = message(open_by_id(&directory, &keys, &[9; 32]));

    assert!(err.contains("not one of your Drives"), "{err}");
}

#[test]
fn list_gives_every_drive_this_mac_opens_with_its_name() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    let drive = init(&directory, &keys, "Drive").unwrap();
    let photos = init(&directory, &keys, "Photos").unwrap();

    let listed = list(&directory, &keys).unwrap();

    let mut names: Vec<_> = listed
        .drives
        .iter()
        .map(|d| (d.name.as_str(), d.drive.id))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [("Drive", drive.drive.id), ("Photos", photos.drive.id)]
    );
    assert_eq!(listed.unopened, 0);
}

#[test]
fn list_counts_the_drives_a_mac_without_the_master_key_cant_open() {
    let (directory, first_mac) = (FakeDirectory::default(), new_mac());
    init(&directory, &first_mac, "Drive").unwrap();
    init(&directory, &first_mac, "Photos").unwrap();

    let listed = list(&directory, &new_mac()).unwrap();

    assert!(listed.drives.is_empty());
    assert_eq!(listed.unopened, 2);
}

#[test]
fn list_on_an_account_with_no_drives_is_empty() {
    let listed = list(&FakeDirectory::default(), &new_mac()).unwrap();

    assert!(listed.drives.is_empty());
    assert_eq!(listed.unopened, 0);
}

#[test]
fn opening_a_name_the_user_does_not_have_lists_the_names_they_do() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    init(&directory, &keys, "Drive").unwrap();
    init(&directory, &keys, "Photos").unwrap();

    let err = message(open(&directory, &keys, "Music"));

    assert!(err.contains("no Drive named \"Music\""), "{err}");
    assert!(err.contains("\"Drive\", \"Photos\""), "{err}");
}

#[test]
fn opening_a_drive_before_any_init_says_to_run_init() {
    let err = message(open(&FakeDirectory::default(), &new_mac(), "Drive"));

    assert!(err.contains("slashfs init"), "{err}");
}

#[test]
fn after_the_stored_master_key_is_lost_the_recovery_key_words_give_access_again() {
    let secrets = Arc::new(MemorySecrets::default());
    let (directory, keys) = (FakeDirectory::default(), secrets.master_keys());
    let made = init(&directory, &keys, "Drive").unwrap();
    let words = recovery_key_of(&keys).words().join(" ");
    directory.move_behind_the_clients_back(&made.drive.id, head(7));
    secrets.clear();
    let err = message(open(&directory, &keys, "Drive"));
    assert!(err.contains("slashfs recover"), "{err}");

    let recovered = recover(&directory, &keys, &words).unwrap();

    let names: Vec<_> = recovered.drives.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, vec!["Drive"]);
    let opened = open(&directory, &keys, "Drive").unwrap();
    assert_eq!(
        opened.drive.keys.newest().to_bytes(),
        made.drive.keys.newest().to_bytes()
    );
    assert_eq!(opened.head, Some(head(7)));
}

#[test]
fn the_recovery_key_code_restores_the_drives_on_another_mac() {
    let (directory, first_mac) = (FakeDirectory::default(), new_mac());
    let made = init(&directory, &first_mac, "Drive").unwrap();
    let code = recovery_key_of(&first_mac).code().to_string();
    let other_mac = new_mac();

    let recovered = recover(&directory, &other_mac, &code).unwrap();

    assert_eq!(recovered.drives.len(), 1);
    assert_eq!(recovered.drives[0].drive.id, made.drive.id);
    assert_eq!(stored(&other_mac), stored(&first_mac));
}

#[test]
fn a_recovery_key_for_another_master_key_is_refused_and_nothing_is_saved() {
    let directory = FakeDirectory::default();
    init(&directory, &new_mac(), "Drive").unwrap();
    let (account_key, workspaces) = (directory.account_key(), directory.workspaces());
    let someone_elses = RecoveryKey::of(&MasterKey::generate());

    for text in [
        someone_elses.words().join(" "),
        someone_elses.code().to_string(),
    ] {
        let new_mac = new_mac();

        let error = drive_error(recover(&directory, &new_mac, &text));

        assert!(matches!(error, DriveError::WrongRecoveryKey), "{error:?}");
        assert_eq!(stored(&new_mac), None);
    }
    assert_eq!(directory.account_key(), account_key);
    assert_eq!(directory.workspaces(), workspaces);
}

/// The error of a `recover` that refused the text as not a Recovery Key.
fn recovery_key_error(result: Result<impl std::fmt::Debug>) -> RecoveryKeyError {
    result
        .unwrap_err()
        .downcast::<RecoveryKeyError>()
        .expect("the error is a RecoveryKeyError")
}

#[test]
fn a_wrong_word_or_a_bad_checksum_is_refused_and_stores_nothing() {
    let (directory, first_mac) = (FakeDirectory::default(), new_mac());
    init(&directory, &first_mac, "Drive").unwrap();
    let key = recovery_key_of(&first_mac);
    let mut words = key.words().to_vec();
    words[4] = "notaword".to_string();
    let code = key.code();
    // One character of the code changed, so its checksum no longer matches.
    let last = code.chars().last().unwrap();
    let typo = format!(
        "{}{}",
        &code[..code.len() - 1],
        if last == 'Z' { 'Y' } else { 'Z' }
    );
    let new_mac = new_mac();

    assert_eq!(
        recovery_key_error(recover(&directory, &new_mac, &words.join(" "))),
        RecoveryKeyError::UnknownWord { position: 5 }
    );
    assert_eq!(
        recovery_key_error(recover(&directory, &new_mac, &typo)),
        RecoveryKeyError::CodeChecksum
    );
    assert_eq!(stored(&new_mac), None);
}

#[test]
fn a_mistyped_recovery_key_is_refused_before_asking_the_coordinator() {
    let new_mac = new_mac();

    let err = message(recover(
        &FakeDirectory::default(),
        &new_mac,
        "abandon ability",
    ));

    assert!(err.contains("it has 2 words"), "{err}");
    assert_eq!(stored(&new_mac), None);
}

#[test]
fn recovering_an_account_with_no_drives_says_to_run_init() {
    let words = RecoveryKey::of(&MasterKey::generate()).words().join(" ");

    let err = message(recover(&FakeDirectory::default(), &new_mac(), &words));

    assert!(err.contains("slashfs init"), "{err}");
}

// The app tells these failures apart by their `DriveError`, and words them itself.

fn drive_error(result: Result<impl std::fmt::Debug>) -> DriveError {
    result
        .unwrap_err()
        .downcast::<DriveError>()
        .expect("the error is a DriveError")
}

#[test]
fn the_recovery_key_of_the_master_key_this_mac_keeps_reads_back_until_it_is_gone() {
    let secrets = Arc::new(MemorySecrets::default());
    let (directory, keys) = (FakeDirectory::default(), secrets.master_keys());
    init(&directory, &keys, "Drive").unwrap();

    let key = recovery::recovery_key(&directory, &keys).unwrap();

    assert_eq!(key, Some(recovery_key_of(&keys)));
    secrets.clear();
    assert_eq!(recovery::recovery_key(&directory, &keys).unwrap(), None);
}

#[test]
fn recover_gives_the_drives_the_recovery_key_opens_with_their_ids() {
    let directory = FakeDirectory::default();
    let first_mac = new_mac();
    let made = init(&directory, &first_mac, "Drive").unwrap();
    let photos = init(&directory, &first_mac, "Photos").unwrap();
    let words = recovery_key_of(&first_mac).words().join(" ");

    let recovered = recover(&directory, &new_mac(), &words).unwrap();

    let mut ids: Vec<_> = recovered
        .drives
        .iter()
        .map(|d| (d.name.clone(), d.drive.id))
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        vec![
            ("Drive".to_string(), made.drive.id),
            ("Photos".to_string(), photos.drive.id),
        ]
    );
    assert_eq!(recovered.unopened, 0);
}

#[test]
fn recovering_an_account_with_no_drives_is_its_own_error() {
    let error = drive_error(recover(
        &FakeDirectory::default(),
        &new_mac(),
        RecoveryKey::of(&MasterKey::generate()).code(),
    ));

    assert!(matches!(error, DriveError::NothingToRecover), "{error:?}");
}

#[test]
fn making_a_drive_on_a_mac_that_needs_the_recovery_key_is_its_own_error() {
    let directory = FakeDirectory::default();
    init(&directory, &new_mac(), "Drive").unwrap();

    let error = drive_error(init(&directory, &new_mac(), "Photos"));

    assert!(
        matches!(error, DriveError::NeedsRecoveryKey { .. }),
        "{error:?}"
    );
}

#[test]
fn a_taken_name_is_its_own_error() {
    let (directory, keys) = (FakeDirectory::default(), new_mac());
    init(&directory, &keys, "Drive").unwrap();

    let error = drive_error(init(&directory, &keys, "Drive"));

    assert!(
        matches!(error, DriveError::NameTaken(ref name) if name == "Drive"),
        "{error:?}"
    );
}

#[test]
fn each_reason_a_name_is_refused_is_its_own_problem() {
    let too_long = "x".repeat(65);
    for (bad, expected) in [
        ("", NameProblem::Empty),
        (too_long.as_str(), NameProblem::TooLong),
        ("a/b", NameProblem::Slash),
        (".hidden", NameProblem::LeadingDot),
        (" padded", NameProblem::EdgeSpace),
        ("tab\there", NameProblem::ControlCharacter),
    ] {
        let error = drive_error(check_name(bad));
        assert!(
            matches!(error, DriveError::InvalidName { problem, .. } if problem == expected),
            "{bad:?}: {error:?}"
        );
    }
}
