//! `slashfs drive list` (issue #38): every Drive the user owns on the network, whether it is
//! mounted on this Mac, and whether "Mount at login" is on for it.
//!
//! The Drives and their names come from the Relayer, unsealed with the Master Key in the
//! Keychain, as when a command opens a Drive by name (ADR-0009). A Drive is mounted here
//! when the mount table has its export. It mounts at login when its launchd job is in the
//! user's LaunchAgents folder, where `slashfs agent install` puts it.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use slashfs_nfs::mount::{self, Mounted};

use crate::agent;
use crate::drives::{self, DriveDirectory};
use crate::json::{self, Events};
use crate::keys::MasterKeyStore;
use crate::mount_cmd::drive_tag;
use crate::storage_backend::Network;

/// What this Mac knows about the user's Drives: what is mounted, and which jobs mount a
/// Drive at login.
pub struct ThisMac {
    /// The slashfs mounts in the mount table, on any network.
    mounts: Vec<Mounted>,
    /// The user's launchd jobs folder.
    launch_agents: PathBuf,
}

impl ThisMac {
    /// This Mac as it is now.
    ///
    /// # Errors
    ///
    /// Returns an error if the mount table cannot be read or `HOME` is not set.
    pub fn read() -> Result<Self> {
        Ok(Self {
            mounts: mount::slashfs_mounts().context("reading the mount table")?,
            launch_agents: agent::launch_agents_dir()?,
        })
    }

    /// Where Drive `drive_id` is mounted, if it is.
    fn mountpoint(&self, drive_id: &[u8; 32]) -> Option<&Path> {
        let tag = drive_tag(drive_id);
        self.mounts
            .iter()
            .find(|m| mount::drive_tag_of(&m.source) == Some(tag.as_str()))
            .map(|m| m.mountpoint.as_path())
    }
}

/// One of the user's Drives, as `drive list` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// The Drive's name.
    pub name: String,
    /// Its Drive ID.
    pub id: [u8; 32],
    /// Where it is mounted on this Mac, if it is.
    pub mountpoint: Option<PathBuf>,
    /// Whether a launchd job mounts it at every login.
    pub mount_at_login: bool,
}

/// Every Drive of the user's that this Mac's Master Key opens, by name, with what
/// `this_mac` says about each.
///
/// # Errors
///
/// As [`drives::all`].
pub fn list(
    directory: &dyn DriveDirectory,
    keys: &dyn MasterKeyStore,
    this_mac: &ThisMac,
) -> Result<Vec<Listed>> {
    let mut listed: Vec<Listed> = drives::all(directory, keys)?
        .into_iter()
        .map(|drive| Listed {
            mountpoint: this_mac.mountpoint(&drive.drive.id).map(Path::to_path_buf),
            mount_at_login: agent::mounts_at_login(&this_mac.launch_agents, &drive.drive.id),
            id: drive.drive.id,
            name: drive.name,
        })
        .collect();
    listed.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(listed)
}

/// `slashfs drive list`: lists the user's Drives on `network` for people.
///
/// # Errors
///
/// Returns an error if the user is not signed in, this Mac has no Master Key for their
/// Drives, or the Relayer, the Keychain or the mount table fails.
pub fn cmd_list(network: Network) -> Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let listed = list(&directory, &keys, &ThisMac::read()?)?;
    print!("{}", describe(&listed, network));
    Ok(())
}

/// [`cmd_list`] under `--json`: one `result` event listing the Drives.
///
/// # Errors
///
/// As [`cmd_list`].
pub fn list_json(network: Network, events: &mut Events<impl Write>) -> Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    send_list(&directory, &keys, &ThisMac::read()?, events)
}

/// Sends the `result` event listing the Drives [`list`] finds.
fn send_list(
    directory: &dyn DriveDirectory,
    keys: &dyn MasterKeyStore,
    this_mac: &ThisMac,
    events: &mut Events<impl Write>,
) -> Result<()> {
    let listed = list(directory, keys, this_mac)?;
    events.result(json::DrivesResult {
        drives: listed.iter().map(json::ListedDrive::from).collect(),
    });
    Ok(())
}

/// `listed` as `slashfs drive list` shows it: one line per Drive.
fn describe(listed: &[Listed], network: Network) -> String {
    if listed.is_empty() {
        return format!(
            "You have no Drives on {} yet. Make one with `slashfs init <name>`.\n",
            network.label()
        );
    }
    let width = listed
        .iter()
        .map(|d| d.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for drive in listed {
        let mounted = match &drive.mountpoint {
            Some(at) => format!("mounted at {}", at.display()),
            None => "not mounted".to_string(),
        };
        let at_login = if drive.mount_at_login {
            ", mounts at login"
        } else {
            ""
        };
        let pad = width - drive.name.chars().count();
        out.push_str(&format!("{}{:pad$}  {mounted}{at_login}\n", drive.name, ""));
    }
    out
}

#[cfg(test)]
mod tests {
    use slashfs_core::crypto::{DriveKey, MasterKey};

    use super::*;
    use crate::drives::RelayerDirectory;
    use crate::drives::testing::MemoryKeys;
    use crate::json::ErrorCode;
    use crate::sign_in::{ClerkApp, Session, SessionStore};
    use crate::storage_backend::Services;

    /// A session that is always fresh, so the Relayer gets its token and Clerk is never
    /// asked.
    struct FreshSession;

    impl SessionStore for FreshSession {
        fn load(&self, _key: &str) -> Result<Option<Session>> {
            Ok(Some(Session {
                access_token: "test-access-token".to_string(),
                refresh_token: None,
                expires_at: u64::MAX,
            }))
        }

        fn save(&self, _key: &str, _session: &Session) -> Result<()> {
            Ok(())
        }
    }

    /// A local fake Relayer whose `GET /v1/drives` lists, for account `user_test`, the
    /// Drives `named`, each with its Drive ID and its key wrapped under `master`.
    fn fake_relayer(master: &MasterKey, named: &[(&str, [u8; 32])]) -> mockito::ServerGuard {
        let drives: Vec<serde_json::Value> = named
            .iter()
            .map(|(name, id)| {
                let wrapped = master.wrap(id, &DriveKey::generate(), name).unwrap();
                serde_json::json!({
                    "driveId": format!("0x{}", agent::hex(id)),
                    "wrappedKey": format!("0x{}", agent::hex(&wrapped)),
                    "head": null,
                })
            })
            .collect();
        let mut relayer = mockito::Server::new();
        relayer
            .mock("GET", "/v1/drives")
            .match_header("authorization", "Bearer test-access-token")
            .with_body(serde_json::json!({ "userId": "user_test", "drives": drives }).to_string())
            .create();
        relayer
    }

    fn directory(relayer: &mockito::ServerGuard) -> RelayerDirectory {
        let services = Services {
            relayer_url: relayer.url(),
            clerk: ClerkApp {
                issuer: "https://clerk.never-asked.invalid".to_string(),
                client_id: "slashfs-cli-test".to_string(),
            },
        };
        RelayerDirectory::connect(&services, FreshSession).unwrap()
    }

    /// A Mac with `mounted` mounted at `/Users/me/slashfs/<name>`, and a job that mounts
    /// each of `at_login` at login. Holds the jobs folder.
    fn this_mac(
        mounted: &[(&str, [u8; 32])],
        at_login: &[[u8; 32]],
    ) -> (ThisMac, tempfile::TempDir) {
        let jobs = tempfile::tempdir().unwrap();
        for id in at_login {
            std::fs::write(
                jobs.path().join(format!("{}.plist", agent::label(id))),
                "<plist/>",
            )
            .unwrap();
        }
        let mounts = mounted
            .iter()
            .map(|(name, id)| Mounted {
                source: mount::source(&mount::export_name(&drive_tag(id))),
                mountpoint: PathBuf::from("/Users/me/slashfs").join(name),
            })
            .collect();
        let mac = ThisMac {
            mounts,
            launch_agents: jobs.path().to_path_buf(),
        };
        (mac, jobs)
    }

    /// The stream `drive list --json` writes against `directory`, `keys` and `this_mac`,
    /// ending with an `error` event as `main` sends it if the listing fails.
    fn stream(
        directory: &dyn DriveDirectory,
        keys: &dyn MasterKeyStore,
        this_mac: &ThisMac,
    ) -> String {
        let mut out = Vec::new();
        let mut events = Events::new(&mut out);
        if let Err(err) = send_list(directory, keys, this_mac, &mut events) {
            events.failed(&err);
        }
        String::from_utf8(out).unwrap()
    }

    const PHOTOS: [u8; 32] = [0x11; 32];
    const WORK: [u8; 32] = [0x22; 32];
    const NOTES: [u8; 32] = [0x33; 32];
    const ARCHIVE: [u8; 32] = [0x44; 32];

    #[test]
    fn drives_in_mixed_states_are_listed_by_name_as_recorded() {
        let master = MasterKey::generate();
        let relayer = fake_relayer(
            &master,
            &[
                ("Photos", PHOTOS),
                ("Work", WORK),
                ("Notes", NOTES),
                ("Archive", ARCHIVE),
            ],
        );
        let keys = MemoryKeys::default();
        keys.save("user_test", &master).unwrap();
        let (mac, _jobs) = this_mac(&[("Photos", PHOTOS), ("Work", WORK)], &[PHOTOS, ARCHIVE]);

        let out = stream(&directory(&relayer), &keys, &mac);

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/drive-list.jsonl")
        );
    }

    #[test]
    fn an_account_with_no_drives_lists_none_even_without_a_master_key() {
        let relayer = fake_relayer(&MasterKey::generate(), &[]);
        let (mac, _jobs) = this_mac(&[], &[]);

        let out = stream(&directory(&relayer), &MemoryKeys::default(), &mac);

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/drive-list-empty.jsonl")
        );
    }

    #[test]
    fn a_mac_without_the_master_key_ends_with_no_master_key_as_recorded() {
        let relayer = fake_relayer(&MasterKey::generate(), &[("Photos", PHOTOS)]);
        let (mac, _jobs) = this_mac(&[], &[]);

        let out = stream(&directory(&relayer), &MemoryKeys::default(), &mac);

        assert_eq!(
            out,
            include_str!("../../../fixtures/cli-json/drive-list-no-master-key.jsonl")
        );
    }

    #[test]
    fn a_master_key_that_opens_none_of_the_drives_is_no_master_key_too() {
        let relayer = fake_relayer(&MasterKey::generate(), &[("Photos", PHOTOS)]);
        let keys = MemoryKeys::default();
        keys.save("user_test", &MasterKey::generate()).unwrap();
        let (mac, _jobs) = this_mac(&[], &[]);

        let err = list(&directory(&relayer), &keys, &mac).unwrap_err();

        assert_eq!(ErrorCode::of(&err), ErrorCode::NoMasterKey);
        assert!(format!("{err:#}").contains("slashfs recover"), "{err:#}");
    }

    #[test]
    fn a_sign_in_the_relayer_refuses_is_not_signed_in() {
        let mut relayer = mockito::Server::new();
        relayer
            .mock("GET", "/v1/drives")
            .with_status(401)
            .with_body(r#"{"error":"not_signed_in","message":"the token has expired"}"#)
            .create();
        let (mac, _jobs) = this_mac(&[], &[]);

        let err = list(&directory(&relayer), &MemoryKeys::default(), &mac).unwrap_err();

        assert_eq!(ErrorCode::of(&err), ErrorCode::NotSignedIn);
    }

    #[test]
    fn people_see_each_drive_on_a_line_with_where_it_is_mounted() {
        let listed = [
            Listed {
                name: "Archive".to_string(),
                id: ARCHIVE,
                mountpoint: None,
                mount_at_login: true,
            },
            Listed {
                name: "My Photos".to_string(),
                id: PHOTOS,
                mountpoint: Some(PathBuf::from("/Users/me/slashfs/My Photos")),
                mount_at_login: false,
            },
        ];

        assert_eq!(
            describe(&listed, Network::Galileo),
            "Archive    not mounted, mounts at login\n\
             My Photos  mounted at /Users/me/slashfs/My Photos\n"
        );
        assert_eq!(
            describe(&[], Network::Galileo),
            "You have no Drives on 0G Galileo yet. Make one with `slashfs init <name>`.\n"
        );
    }
}
