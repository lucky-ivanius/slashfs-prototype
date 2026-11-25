//! The reminder to copy the Recovery Key, and the device IDs it counts (SPEC §5.8,
//! ADR-0019): it shows while the account has opened Drives on only one device and the user
//! hasn't copied the key.

use std::sync::Arc;

use slashfs_client::devices::{record_this_device, this_device};
use slashfs_client::drives::{DriveDirectory, init};
use slashfs_client::recovery::reminds;
use slashfs_client::sign_in::ClerkApp;
use slashfs_client::testing::{FakeDirectory, MemorySecrets};

fn app() -> ClerkApp {
    ClerkApp {
        issuer: "https://clerk.slashfs.invalid".to_string(),
        client_id: "slashfs-test".to_string(),
    }
}

/// A device: its secret store, which keeps its device ID and its Master Keys.
fn device() -> Arc<MemorySecrets> {
    Arc::new(MemorySecrets::default())
}

#[test]
fn a_new_account_on_one_mac_is_reminded() {
    let (directory, mac) = (FakeDirectory::default(), device());
    init(&directory, &mac.master_keys(), "Drive").unwrap();

    record_this_device(&directory, &app(), mac.as_ref()).unwrap();

    assert!(reminds(&directory, &mac.master_keys()).unwrap());
}

#[test]
fn the_reminder_stops_once_the_recovery_key_is_copied() {
    let (directory, mac) = (FakeDirectory::default(), device());
    init(&directory, &mac.master_keys(), "Drive").unwrap();
    record_this_device(&directory, &app(), mac.as_ref()).unwrap();

    directory.mark_recovery_key_copied().unwrap();

    assert!(!reminds(&directory, &mac.master_keys()).unwrap());
}

#[test]
fn the_reminder_stops_once_a_second_mac_opens_a_drive() {
    let (directory, first, second) = (FakeDirectory::default(), device(), device());
    init(&directory, &first.master_keys(), "Drive").unwrap();
    record_this_device(&directory, &app(), first.as_ref()).unwrap();

    record_this_device(&directory, &app(), second.as_ref()).unwrap();

    assert!(!reminds(&directory, &first.master_keys()).unwrap());
}

#[test]
fn the_same_mac_opening_drives_again_still_counts_once() {
    let (directory, mac) = (FakeDirectory::default(), device());
    init(&directory, &mac.master_keys(), "Drive").unwrap();

    for _ in 0..3 {
        record_this_device(&directory, &app(), mac.as_ref()).unwrap();
    }

    assert_eq!(directory.device_count(), 1);
    assert!(reminds(&directory, &mac.master_keys()).unwrap());
}

#[test]
fn a_mac_without_the_master_key_is_not_reminded_of_a_key_it_cant_show() {
    let (directory, first) = (FakeDirectory::default(), device());
    init(&directory, &first.master_keys(), "Drive").unwrap();

    assert!(!reminds(&directory, &device().master_keys()).unwrap());
}

#[test]
fn a_device_keeps_its_id_and_each_device_has_its_own() {
    let (first, second) = (device(), device());

    let id = this_device(&app(), first.as_ref()).unwrap();

    assert_eq!(this_device(&app(), first.as_ref()).unwrap(), id);
    assert_ne!(this_device(&app(), second.as_ref()).unwrap(), id);
}
