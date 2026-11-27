//! The `slashfs` command-line client (SPEC §4.1).
//!
//! - `slashfs login` signs in with Clerk in the browser and keeps the session in the macOS
//!   Keychain. Every other command except `unmount` needs it (SPEC §4.2).
//! - `slashfs init [name]` sets slashfs up on this Mac and makes a Drive. The first time,
//!   it creates the Master Key and keeps it in the Keychain, showing nothing. The Drive's
//!   Key, wrapped under the Workspace Key, goes to the Drive's Durable Object on the
//!   Coordinator.
//! - `slashfs recover` puts the Master Key on a Mac from the Recovery Key, as the 24 words
//!   or the code, and `slashfs recovery-key` shows it in both forms.
//! - `slashfs seed <drive> <dir>` commits a local folder as the whole content of a Drive,
//!   reads every file back to prove the round-trip, and moves the Drive's Head. If another
//!   writer Committed meanwhile, the seed is merged with theirs path by path (SPEC §5.6).
//! - `slashfs cat <drive> <path>` reads a file back from a Drive and writes it to stdout.
//! - `slashfs mount <drive> [mountpoint]` mounts a Drive over loopback NFS and serves it
//!   until it is unmounted. Saved files are Committed a few seconds after the last change.
//!   Several Macs may mount and write to one Drive at once (SPEC §5.6).
//!   `slashfs unmount [mountpoint]` unmounts it, and waits until nothing is Pending.
//! - `slashfs status` shows each mounted Drive's Pending bytes and its last Commit.
//!
//! With `SLASHFS_AGENT_TOKEN` set to an Agent token, `mount` signs in as that Agent, with no
//! Keychain and no `login`, and mounts only the Agent's Drives (ADR-0018).
//!
//! Drives are named: the Head comes from the Coordinator and the keys from the Keychain
//! (ADR-0009). Drive *content* never touches local disk (SPEC §1): a seeded folder is only
//! ever read, `cat` output goes to stdout, and a mount keeps what is saved in RAM.
//!
//! Sign-in, the Drives and their mounts are `slashfs-client`'s; this binary parses
//! commands and talks to the terminal. The CLI keeps its secrets in the legacy Keychain (see
//! [`keychain`]). It is for development only, and never mounts at login: the macOS app
//! does (ADR-0013).
//!
//! Every command defaults to 0G Galileo. See [`slashfs_client::network`] for the networks
//! and the services each one uses.

mod drives;
mod keychain;
mod mount_cmd;
mod network_arg;
mod source_walk;
mod status;

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};
use slashfs_client::Network;
use slashfs_client::drives::DriveHeads;
use slashfs_client::keys::MasterKeys;
use slashfs_client::network::{Access, Services};
use slashfs_client::sign_in;
use slashfs_core::{Head, SourceDir, Storage};

use drives::DriveDirectory;
use keychain::Keychain;
use network_arg::NetworkArg;

/// slashfs: a zero-disk virtual drive backed by 0G Storage.
#[derive(Parser)]
#[command(name = "slashfs", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in with your invited account, so the Coordinator pays for your Commits.
    ///
    /// Opens the sign-in page in your browser and waits for you to finish. The session is
    /// kept in the macOS Keychain.
    Login {
        /// The network to sign in for. Each 0G network has its own Coordinator.
        #[arg(long, value_enum, default_value_t = NetworkArg::Galileo)]
        network: NetworkArg,
    },

    /// Set slashfs up on this Mac, and make a Drive.
    ///
    /// The first time, this creates your Master Key and keeps it in the macOS Keychain.
    /// Later runs make more Drives with the same Master Key. `slashfs recovery-key` shows it
    /// as your Recovery Key.
    Init {
        /// The new Drive's name. It is only ever stored encrypted.
        #[arg(default_value = drives::DEFAULT_DRIVE_NAME)]
        name: String,

        /// The network to make the Drive on.
        #[arg(long, value_enum, default_value_t = NetworkArg::Galileo)]
        network: NetworkArg,
    },

    /// Put your Master Key on this Mac from your Recovery Key.
    ///
    /// Use it on a new Mac, or if this Mac's Keychain lost the Master Key. Enter the 24
    /// words or the code. It is read from the terminal without being shown, or from stdin
    /// if that is not a terminal.
    Recover {
        /// The network your Drives are on.
        #[arg(long, value_enum, default_value_t = NetworkArg::Galileo)]
        network: NetworkArg,
    },

    /// Show your Recovery Key: your Master Key as 24 words and as a code.
    ///
    /// Either one, with your sign-in, opens your Drives on a Mac that doesn't have your
    /// Master Key. Keep a copy somewhere safe.
    RecoveryKey {
        /// The network your Drives are on.
        #[arg(long, value_enum, default_value_t = NetworkArg::Galileo)]
        network: NetworkArg,
    },

    /// Commit a local folder as the whole content of a Drive, and verify the round-trip.
    Seed {
        /// The Drive's name.
        drive: String,

        /// The folder to seed. It is only read, never written.
        dir: PathBuf,

        /// The network the Drive is on. The Coordinator pays.
        #[arg(long, value_enum, default_value_t = NetworkArg::Galileo)]
        network: NetworkArg,
    },

    /// Read a file back from a Drive and write it to stdout.
    Cat {
        /// The Drive's name.
        drive: String,

        /// Slash-separated path of the file within the Drive.
        path: String,

        /// The Workspace the Drive is in: its ID, or a shared Workspace's name. Without it, a
        /// name two of your Drives have is the one in your personal Workspace.
        #[arg(long)]
        workspace: Option<String>,

        /// The network the Drive is on.
        #[arg(long, value_enum, default_value_t = NetworkArg::Galileo)]
        network: NetworkArg,
    },

    /// Mount a Drive and serve it until it is unmounted.
    ///
    /// Runs in the foreground. A save returns as soon as it is encrypted in RAM, and is
    /// Committed to 0G a few seconds after the last change. Unmount with `slashfs unmount`
    /// from another terminal, by ejecting the Drive in Finder, or with Ctrl-C here; this
    /// then Commits whatever is still Pending before it quits.
    ///
    /// Several Macs may write to one Drive at once. Changes to different files all land;
    /// when two Macs change the same file, the later Commit wins. Changes made on another
    /// Mac show here within seconds.
    ///
    /// With SLASHFS_AGENT_TOKEN set, it signs in as that Agent instead of with `slashfs
    /// login`, and mounts one of the Agent's Drives, read-only if the Agent is.
    Mount {
        /// The Drive's name.
        drive: String,

        /// An empty folder to mount the Drive on. Created if missing. Defaults to
        /// `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive ID>`.
        mountpoint: Option<PathBuf>,

        /// The Workspace the Drive is in: its ID, or a shared Workspace's name. Without it, a
        /// name two of your Drives have is the one in your personal Workspace.
        #[arg(long)]
        workspace: Option<String>,

        /// The network the Drive is on.
        #[arg(long, value_enum, default_value_t = NetworkArg::Galileo)]
        network: NetworkArg,
    },

    /// Unmount a mounted Drive, or every mounted Drive if no mountpoint is given.
    ///
    /// Waits until everything saved on the Drive is Committed.
    Unmount {
        /// Where the Drive is mounted.
        mountpoint: Option<PathBuf>,

        /// Unmount even if files are open on the Drive; reads of them then fail.
        #[arg(long)]
        force: bool,
    },

    /// Show how much each mounted Drive has Pending, and when it last Committed.
    Status,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None => ExitCode::SUCCESS, // `slashfs --version` / `--help` handled by clap.
        Some(Command::Login { network }) => run(|| cmd_login(network.into())),
        Some(Command::Init { name, network }) => run(|| cmd_init(&name, network.into())),
        Some(Command::Recover { network }) => run(|| cmd_recover(network.into())),
        Some(Command::RecoveryKey { network }) => run(|| cmd_recovery_key(network.into())),
        Some(Command::Seed {
            drive,
            dir,
            network,
        }) => run(|| cmd_seed(&drive, &dir, network.into())),
        Some(Command::Cat {
            drive,
            path,
            workspace,
            network,
        }) => run(|| cmd_cat(&drive, workspace.as_deref(), &path, network.into())),
        Some(Command::Mount {
            drive,
            mountpoint,
            workspace,
            network,
        }) => run(|| {
            init_logging();
            mount_cmd::mount(&drive, workspace.as_deref(), mountpoint, network.into())
        }),
        Some(Command::Unmount { mountpoint, force }) => {
            run(|| mount_cmd::unmount(mountpoint, force))
        }
        Some(Command::Status) => run(mount_cmd::status),
    }
}

/// Sends the warnings of the NFS server and the mount to stderr.
fn init_logging() {
    tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::WARN)
        .with_writer(std::io::stderr)
        .init();
}

/// Runs a command, turning any error into a non-zero exit with a message on stderr.
fn run(f: impl FnOnce() -> anyhow::Result<()>) -> ExitCode {
    match f() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // Print the whole error chain so the cause is visible (obs-error-chain).
            eprintln!("slashfs: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn cmd_login(network: Network) -> anyhow::Result<()> {
    let services = Services::for_network(network)?;
    sign_in::login(&services.clerk, &Keychain, |url| {
        eprintln!(
            "slashfs: opening your browser to sign in. If it does not open, visit:\n\n  {url}\n"
        );
        open_in_browser(url)
    })?;
    eprintln!("slashfs: signed in for {}.", network.label());
    Ok(())
}

/// Opens `url` in the user's browser.
fn open_in_browser(url: &str) -> anyhow::Result<()> {
    let status = std::process::Command::new("open")
        .arg(url)
        .status()
        .context("running `open` to show the sign-in page")?;
    anyhow::ensure!(status.success(), "`open` could not show the sign-in page");
    Ok(())
}

fn cmd_init(name: &str, network: Network) -> anyhow::Result<()> {
    drives::check_name(name)?;
    let (directory, keys) = drives::signed_in(network)?;
    let made = drives::init(&directory, &keys, name)?;
    let name = &made.name;
    eprintln!(
        "slashfs: made Drive {name:?} on {}. Mount it with `slashfs mount {}`.",
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

fn cmd_recover(network: Network) -> anyhow::Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let recovery_key = read_recovery_key()?;
    let recovered = drives::recover(&directory, &keys, &recovery_key)?;
    let names: Vec<String> = recovered
        .drives
        .iter()
        .map(|d| format!("{:?}", d.name))
        .collect();
    eprintln!(
        "slashfs: your Master Key is on this Mac now. It opens {}.",
        names.join(", ")
    );
    Ok(())
}

/// Reads the Recovery Key without echoing it, or from stdin if it is not a terminal.
fn read_recovery_key() -> anyhow::Result<String> {
    if std::io::stdin().is_terminal() {
        return rpassword::prompt_password(
            "Recovery Key (the 24 words or the code, not shown as you type): ",
        )
        .context("reading the Recovery Key");
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .context("reading the Recovery Key from stdin")?;
    Ok(text)
}

fn cmd_recovery_key(network: Network) -> anyhow::Result<()> {
    let (directory, keys) = drives::signed_in(network)?;
    let key = slashfs_client::recovery::recovery_key(&directory, &keys)?.context(
        "this Mac has no Master Key yet; run `slashfs init` to set slashfs up, or \
         `slashfs recover` to enter your Recovery Key",
    )?;
    eprintln!(
        "slashfs: this is your Recovery Key, as 24 words and as a code. Either one, with your \
         sign-in, opens your Drives on a Mac that doesn't have your Master Key. Keep a copy \
         somewhere safe.\n"
    );
    let mut out = std::io::stdout().lock();
    for (r, row) in key.words().chunks(4).enumerate() {
        let line: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, word)| format!("{:>2}. {word:<10}", r * 4 + i + 1))
            .collect();
        writeln!(out, "  {}", line.join(" ").trim_end())?;
    }
    writeln!(out, "\n  {}\n", key.code())?;
    Ok(())
}

fn cmd_seed(name: &str, dir: &Path, network: Network) -> anyhow::Result<()> {
    drives::check_name(name)?;
    let source = source_walk::read_dir(dir)?;
    let (directory, keys) = drives::signed_in(network)?;
    let store = slashfs_client::network::connect(network, Access::Write(Keychain::shared()))?;

    seed_into(&store, &directory, &keys, name, &source)?;

    eprintln!(
        "slashfs: seeded and verified {} file(s) in Drive {name:?} on {}. Mount it with \
         `slashfs mount {}`.",
        source_walk::file_count(&source),
        network.label(),
        drives::shell_word(name)
    );
    Ok(())
}

/// What `seed` does once it is connected: commits `source` as the whole content of the
/// Drive called `name`, reads every file back to check the round-trip, then moves the
/// Drive's Head from the Head it started from. If another writer Committed meanwhile, the
/// seed is merged with theirs path by path, and what they changed that the seed did not
/// stays (SPEC §5.6). Returns the new Head.
fn seed_into<S: Storage>(
    store: &S,
    directory: &(dyn DriveDirectory + Sync),
    keys: &MasterKeys,
    name: &str,
    source: &SourceDir,
) -> anyhow::Result<Head> {
    let target = drives::open(directory, keys, name)?;
    let start = target.head;
    eprintln!(
        "slashfs: committing {} file(s) to Drive {name:?}...",
        source_walk::file_count(source)
    );
    let head = slashfs_core::seed(store, &target.drive, source, start)?;

    // Every file reads back byte-identical before the Commit becomes the Drive's Head.
    eprintln!("slashfs: reading every file back to verify...");
    source_walk::verify_round_trip(store, &target.drive, head, source)?;

    slashfs_core::land(
        store,
        &target.drive,
        &DriveHeads::new(directory, target.opener.clone()),
        start,
        head,
    )
    .with_context(|| format!("moving the Head of Drive {name:?}"))
}

fn cmd_cat(
    name: &str,
    workspace: Option<&str>,
    path: &str,
    network: Network,
) -> anyhow::Result<()> {
    let target = drives::open_signed_in(network, workspace, name)?;
    let head = drives::seeded_head(&target)?;
    let store = slashfs_client::network::connect(network, Access::Read)?;
    let bytes = slashfs_core::cat(&store, &target.drive, head, path)?;

    let mut out = std::io::stdout().lock();
    out.write_all(&bytes)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use slashfs_core::storage::fake::FakeStorage;

    use slashfs_client::drives::HeadDirectory;
    use slashfs_client::testing::{FakeDirectory, MemorySecrets};

    use super::*;

    /// The Master Keys of a Mac that has none yet.
    fn new_mac() -> MasterKeys {
        std::sync::Arc::new(MemorySecrets::default()).master_keys()
    }

    fn folder(files: &[(&str, &[u8])]) -> SourceDir {
        let mut dir = SourceDir::new();
        for (name, bytes) in files {
            dir.insert_file(*name, bytes.to_vec());
        }
        dir
    }

    #[test]
    fn after_init_and_seed_the_drive_opens_by_name_alone() {
        let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
        drives::init(&directory, &keys, "Drive").unwrap();

        let head = seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"hello")]),
        )
        .unwrap();

        // What `mount` and `cat` do: the Head from the Coordinator, the keys from the Keychain.
        let opened = drives::open(&directory, &keys, "Drive").unwrap();
        assert_eq!(opened.head, Some(head));
        let read = slashfs_core::cat(&store, &opened.drive, head, "a.txt").unwrap();
        assert_eq!(read, b"hello");
    }

    #[test]
    fn a_second_seed_moves_the_head_on_from_the_first() {
        let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
        drives::init(&directory, &keys, "Drive").unwrap();
        let first = seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"one")]),
        )
        .unwrap();

        let second = seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"two")]),
        )
        .unwrap();

        assert_ne!(second, first);
        let opened = drives::open(&directory, &keys, "Drive").unwrap();
        assert_eq!(opened.head, Some(second));
        assert_eq!(
            slashfs_core::cat(&store, &opened.drive, second, "a.txt").unwrap(),
            b"two"
        );
    }

    /// The Coordinator as a seed sees it when another Mac Commits to the Drive while the seed
    /// runs: right before the seed's first Head move, another writer saves `theirs.txt`.
    struct RacedDirectory<'a> {
        inner: &'a FakeDirectory,
        store: &'a FakeStorage,
        keys: &'a MasterKeys,
        raced: AtomicBool,
    }

    impl DriveDirectory for RacedDirectory<'_> {
        fn list(&self) -> anyhow::Result<slashfs_client::drives::Listing> {
            self.inner.list()
        }

        fn set_account_key(&self, public_key: &[u8; 32]) -> anyhow::Result<()> {
            self.inner.set_account_key(public_key)
        }

        fn account(&self) -> anyhow::Result<slashfs_core::coordinator::AccountRecord> {
            self.inner.account()
        }

        fn record_device(&self, device: &slashfs_client::devices::DeviceId) -> anyhow::Result<()> {
            self.inner.record_device(device)
        }

        fn mark_recovery_key_copied(&self) -> anyhow::Result<()> {
            self.inner.mark_recovery_key_copied()
        }

        fn create_personal_workspace(&self, wrapped_key: &[u8]) -> anyhow::Result<()> {
            self.inner.create_personal_workspace(wrapped_key)
        }

        fn create(&self, drive: &slashfs_core::coordinator::NewDrive) -> anyhow::Result<()> {
            self.inner.create(drive)
        }

        fn agents(
            &self,
            workspace_id: &str,
        ) -> anyhow::Result<Vec<slashfs_core::coordinator::AgentRecord>> {
            self.inner.agents(workspace_id)
        }

        fn create_agent(
            &self,
            workspace_id: &str,
            agent: &slashfs_core::coordinator::NewAgent,
        ) -> anyhow::Result<slashfs_core::coordinator::CreatedAgent> {
            self.inner.create_agent(workspace_id, agent)
        }

        fn remove_agent(&self, workspace_id: &str, agent_id: &[u8; 16]) -> anyhow::Result<()> {
            self.inner.remove_agent(workspace_id, agent_id)
        }

        fn create_shared_workspace(&self, name: &str) -> anyhow::Result<String> {
            self.inner.create_shared_workspace(name)
        }

        fn set_up_shared_workspace(
            &self,
            workspace_id: &str,
            sealed_key: &[u8],
        ) -> anyhow::Result<()> {
            self.inner.set_up_shared_workspace(workspace_id, sealed_key)
        }

        fn invite(&self, workspace_id: &str, email: &str) -> anyhow::Result<()> {
            self.inner.invite(workspace_id, email)
        }

        fn invitations(&self) -> anyhow::Result<Vec<slashfs_core::coordinator::Invitation>> {
            self.inner.invitations()
        }

        fn accept_invitation(&self, workspace_id: &str) -> anyhow::Result<()> {
            self.inner.accept_invitation(workspace_id)
        }

        fn decline_invitation(&self, workspace_id: &str) -> anyhow::Result<()> {
            self.inner.decline_invitation(workspace_id)
        }

        fn seal_for_member(
            &self,
            workspace_id: &str,
            user_id: &str,
            generation: u32,
            sealed_key: &[u8],
        ) -> anyhow::Result<()> {
            self.inner
                .seal_for_member(workspace_id, user_id, generation, sealed_key)
        }
    }

    impl HeadDirectory for RacedDirectory<'_> {
        fn head(&self, drive_id: &[u8; 32]) -> anyhow::Result<Option<Head>> {
            self.inner.head(drive_id)
        }

        fn move_head(
            &self,
            drive_id: &[u8; 32],
            expected: Option<Head>,
            head: Head,
            generation: u32,
        ) -> anyhow::Result<()> {
            if !self.raced.swap(true, Ordering::SeqCst) {
                let other = drives::open(self.inner, self.keys, "Drive")?;
                let mut saved = SourceDir::new();
                saved.insert_file("a.txt", b"one".to_vec());
                saved.insert_file("theirs.txt", b"saved on another Mac".to_vec());
                let theirs = slashfs_core::seed(self.store, &other.drive, &saved, other.head)?;
                self.inner
                    .move_head(drive_id, other.head, theirs, generation)?;
            }
            self.inner.move_head(drive_id, expected, head, generation)
        }

        fn sealed_keys(
            &self,
            drive_id: &[u8; 32],
        ) -> anyhow::Result<slashfs_client::generations::SealedKeys> {
            self.inner.sealed_keys(drive_id)
        }

        fn add_generation(
            &self,
            drive_id: &[u8; 32],
            generation: &slashfs_core::coordinator::NewGeneration,
        ) -> anyhow::Result<()> {
            self.inner.add_generation(drive_id, generation)
        }

        fn live_sync(
            &self,
            drive_id: &[u8; 32],
        ) -> anyhow::Result<Box<dyn slashfs_client::drives::LiveConnection>> {
            self.inner.live_sync(drive_id)
        }
    }

    #[test]
    fn a_seed_while_another_mac_writes_to_the_drive_merges_with_what_it_saved() {
        let (store, directory, keys) = (FakeStorage::new(), FakeDirectory::default(), new_mac());
        drives::init(&directory, &keys, "Drive").unwrap();
        seed_into(
            &store,
            &directory,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"one")]),
        )
        .unwrap();
        let raced = RacedDirectory {
            inner: &directory,
            store: &store,
            keys: &keys,
            raced: AtomicBool::new(false),
        };

        let head = seed_into(
            &store,
            &raced,
            &keys,
            "Drive",
            &folder(&[("a.txt", b"two")]),
        )
        .unwrap();

        let opened = drives::open(&directory, &keys, "Drive").unwrap();
        assert_eq!(opened.head, Some(head));
        assert_eq!(
            slashfs_core::cat(&store, &opened.drive, head, "a.txt").unwrap(),
            b"two"
        );
        assert_eq!(
            slashfs_core::cat(&store, &opened.drive, head, "theirs.txt").unwrap(),
            b"saved on another Mac"
        );
    }
}
