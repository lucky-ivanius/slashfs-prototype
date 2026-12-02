use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slashfs_client::agents::{self, AgentError};
use slashfs_client::drives::{self, DriveDirectory, HeadDirectory, NamedDrive};
use slashfs_client::keys::MasterKeys;
use slashfs_client::mount::{self, MountEnv, MountHandle, MountOptions, MountState, Timings};
use slashfs_client::reference::{Kind, ReferenceError};
use slashfs_client::testing::{FakeDirectory, FakeMemoryPressure, FakeMounts, MemorySecrets};
use slashfs_client::workspaces::{self, Invitation, Workspace, WorkspaceError};
use slashfs_core::CommitConfig;
use slashfs_core::coordinator::{CoordinatorError, DriveAccess};
use slashfs_core::storage::fake::FakeStorage;
use slashfs_core::view::ReaderConfig;

fn quick() -> Timings {
    Timings {
        mount_poll: Duration::from_millis(5),
        unmount_patience: Duration::from_millis(50),
        unmount_retry: Duration::from_millis(5),
        drain_poll: Duration::from_millis(5),
        drain_note: Duration::from_secs(60),
        linger: Duration::from_millis(30),
        memory_poll: Duration::from_millis(50),
        commit: CommitConfig {
            idle: Duration::from_millis(20),
            retry: Duration::from_millis(10),
            max_retry: Duration::from_millis(10),
            ..CommitConfig::default()
        },
        live_poll: Duration::from_millis(5),
        live_retry: Duration::from_millis(5),
        live_max_retry: Duration::from_millis(20),
    }
}

struct Mac {
    directory: Arc<FakeDirectory>,
    keys: MasterKeys,
    env: Arc<MountEnv<Arc<FakeMounts>>>,
    mounts: Arc<FakeMounts>,
    home: tempfile::TempDir,
    _sockets: tempfile::TempDir,
}

impl Mac {
    fn set_up(directory: FakeDirectory, first: &str) -> Self {
        let mounts = Arc::new(FakeMounts::default());
        let sockets = tempfile::tempdir().unwrap();
        let mac = Self {
            directory: Arc::new(directory),
            keys: Arc::new(MemorySecrets::default()).master_keys(),
            env: Arc::new(MountEnv {
                adapter: Arc::clone(&mounts),
                status_dir: sockets.path().join("slashfs"),
                memory: Arc::new(FakeMemoryPressure::default()),
                reader: ReaderConfig::default(),
                timings: quick(),
            }),
            mounts,
            home: tempfile::tempdir().unwrap(),
            _sockets: sockets,
        };
        drives::init(mac.directory.as_ref(), &mac.keys, first).unwrap();
        mac
    }

    fn mountpoint(&self, name: &str) -> PathBuf {
        self.home.path().join("slashfs").join(name)
    }

    /// The one Drive named `name` among all this account's Workspaces
    fn open(&self, name: &str) -> NamedDrive {
        let listed = drives::list(self.directory.as_ref(), &self.keys).unwrap();
        let mut named = listed.drives.iter().filter(|d| d.name == name);
        let drive = named
            .next()
            .unwrap_or_else(|| panic!("a Drive named {name:?}"));
        assert!(named.next().is_none(), "one Drive named {name:?}");
        drives::open_by_id(self.directory.as_ref(), &self.keys, &drive.drive.id).unwrap()
    }

    fn mount(&self, storage: &Arc<FakeStorage>, name: &str) -> MountHandle {
        let handle = mount::start(
            &self.env,
            Arc::clone(storage),
            Arc::clone(&self.directory) as Arc<dyn DriveDirectory> as _,
            self.open(name),
            MountOptions::new(self.mountpoint(name)),
            |_| {},
        )
        .unwrap();
        eventually("the Drive mounts", || {
            handle.status().state == MountState::Mounted
        });
        handle
    }

    fn workspaces(&self) -> Vec<Workspace> {
        drives::list(self.directory.as_ref(), &self.keys)
            .unwrap()
            .workspaces
    }

    fn drive_names(&self) -> Vec<String> {
        let mut names: Vec<_> = drives::list(self.directory.as_ref(), &self.keys)
            .unwrap()
            .drives
            .into_iter()
            .map(|d| d.name)
            .collect();
        names.sort_unstable();
        names
    }

    fn invitations(&self) -> Vec<Invitation> {
        drives::list(self.directory.as_ref(), &self.keys)
            .unwrap()
            .invitations
    }

    fn invite(&self, workspace_id: &str, email: &str) -> anyhow::Result<()> {
        workspaces::invite(self.directory.as_ref(), &self.keys, workspace_id, email)
    }
}

struct Team {
    storage: Arc<FakeStorage>,
    alice: Mac,
    bob: Mac,
    acme: Workspace,
}

impl Team {
    fn new() -> Self {
        let alice = Mac::set_up(FakeDirectory::for_user("user_alice"), "Alice's");
        let bob = Mac::set_up(
            alice
                .directory
                .another_account("user_bob", "bob@example.com"),
            "Bob's",
        );
        let acme = workspaces::create(alice.directory.as_ref(), &alice.keys, "Acme").unwrap();
        drives::create(alice.directory.as_ref(), &alice.keys, &acme.id, "Plans").unwrap();
        Self {
            storage: Arc::new(FakeStorage::new()),
            alice,
            bob,
            acme,
        }
    }

    fn add_bob(&self) {
        self.alice.invite(&self.acme.id, "bob@example.com").unwrap();
        self.bob.directory.accept_in_clerk(&self.acme.id).unwrap();
        self.alice.workspaces();
    }
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let give_up = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < give_up, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn workspace_error(err: &anyhow::Error) -> Option<&WorkspaceError> {
    err.downcast_ref::<WorkspaceError>()
}

#[test]
fn an_invited_account_sees_only_the_workspaces_name_and_who_invited_it_until_it_accepts() {
    let team = Team::new();

    team.alice
        .invite(&team.acme.id, " Bob@Example.com ")
        .unwrap();

    let invitations = team.bob.invitations();
    assert_eq!(invitations.len(), 1);
    assert_eq!(invitations[0].workspace_id, team.acme.id);
    assert_eq!(invitations[0].workspace_name, "Acme");
    assert!(invitations[0].accept_url.is_some());
    assert_eq!(
        team.bob.workspaces().len(),
        1,
        "only his personal Workspace"
    );
    assert_eq!(team.bob.drive_names(), ["Bob's"]);
}

#[test]
fn an_admin_invites_an_account_which_accepts_and_once_an_admins_app_lists_it_mounts_and_writes() {
    let team = Team::new();
    team.alice.invite(&team.acme.id, "bob@example.com").unwrap();

    team.bob.directory.accept_in_clerk(&team.acme.id).unwrap();

    let waiting = drives::list(team.bob.directory.as_ref(), &team.bob.keys).unwrap();
    assert!(waiting.invitations.is_empty());
    assert_eq!(
        waiting
            .joining
            .iter()
            .map(|w| w.id.as_str())
            .collect::<Vec<_>>(),
        [team.acme.id.as_str()]
    );
    assert_eq!(
        team.bob.drive_names(),
        ["Bob's"],
        "Bob waits until an Admin's app seals the Workspace Key to him"
    );
    team.alice.workspaces();

    let bobs = drives::list(team.bob.directory.as_ref(), &team.bob.keys).unwrap();
    let mut names: Vec<_> = bobs.drives.iter().map(|d| d.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Bob's", "Plans"]);
    assert_eq!(bobs.unopened, 0);
    assert!(bobs.joining.is_empty());
    assert_eq!(
        bobs.workspaces,
        [
            Workspace {
                id: "user_bob".into(),
                name: None,
                personal: true,
                admin: true,
            },
            Workspace {
                id: team.acme.id.clone(),
                name: Some("Acme".into()),
                personal: false,
                admin: false,
            },
        ]
    );

    let bobs_mount = team.bob.mount(&team.storage, "Plans");
    team.bob
        .mounts
        .save(
            &team.bob.mountpoint("Plans"),
            "from-bob.txt",
            b"Bob wrote this",
        )
        .unwrap();
    let plans = team.alice.open("Plans");
    eventually("Bob's Commit lands", || {
        team.alice
            .directory
            .head(&plans.drive.id)
            .unwrap()
            .is_some()
    });

    let head = team.alice.directory.head(&plans.drive.id).unwrap().unwrap();
    assert_eq!(
        slashfs_core::cat(team.storage.as_ref(), &plans.drive, head, "from-bob.txt").unwrap(),
        b"Bob wrote this",
        "Alice reads what Bob wrote with the Drive Key her own Mac opened"
    );
    bobs_mount.control().unmount(false).unwrap();
    bobs_mount.wait().unwrap();
}

#[test]
fn every_member_makes_drives_in_the_workspace_which_every_other_member_opens() {
    let team = Team::new();
    team.add_bob();

    let made = drives::create(
        team.bob.directory.as_ref(),
        &team.bob.keys,
        &team.acme.id,
        "Logs",
    )
    .unwrap();

    assert_eq!(made.workspace_id, team.acme.id);
    assert_eq!(team.alice.open("Logs").drive.id, made.drive.id);
}

#[test]
fn an_account_that_isnt_a_member_gets_the_workspaces_drives_refused() {
    let team = Team::new();
    let plans = team.alice.open("Plans");

    let bobs = drives::list(team.bob.directory.as_ref(), &team.bob.keys).unwrap();
    let opened = drives::open(
        team.bob.directory.as_ref(),
        &team.bob.keys,
        None,
        &plans.hex_id(),
    );
    let made = drives::create(
        team.bob.directory.as_ref(),
        &team.bob.keys,
        &team.acme.id,
        "Mine now",
    );
    let refused = [
        team.bob.directory.head(&plans.drive.id).map(drop),
        team.bob.directory.sealed_keys(&plans.drive.id).map(drop),
        team.bob.directory.live_sync(&plans.drive.id).map(drop),
    ];

    assert_eq!(
        bobs.drives
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["Bob's"]
    );
    assert_eq!(bobs.workspaces.len(), 1, "only his personal Workspace");
    assert!(opened.is_err());
    assert_eq!(
        workspace_error(&made.unwrap_err()),
        Some(&WorkspaceError::NoSuchWorkspace)
    );
    for result in refused {
        let err = result.unwrap_err();
        assert!(
            matches!(
                err.downcast_ref::<CoordinatorError>(),
                Some(CoordinatorError::DriveNotFound(_))
            ),
            "{err:#}"
        );
    }
}

#[test]
fn the_drives_list_while_the_invitations_cant_be_read() {
    let team = Team::new();
    team.alice.invite(&team.acme.id, "bob@example.com").unwrap();
    team.bob.directory.fail_invitations(true);

    let bobs = drives::list(team.bob.directory.as_ref(), &team.bob.keys).unwrap();

    assert_eq!(bobs.drives.len(), 1);
    assert!(bobs.invitations.is_empty());
    team.bob.directory.fail_invitations(false);
    assert_eq!(team.bob.invitations().len(), 1);
}

#[test]
fn a_declined_invitation_is_gone_and_adds_nobody() {
    let team = Team::new();
    team.alice.invite(&team.acme.id, "bob@example.com").unwrap();

    workspaces::decline(team.bob.directory.as_ref(), &team.acme.id).unwrap();
    let accepted = team.bob.directory.accept_in_clerk(&team.acme.id);
    team.alice.workspaces();

    assert!(team.bob.invitations().is_empty());
    assert!(accepted.is_err(), "the link no longer works");
    assert_eq!(team.bob.workspaces().len(), 1);
    assert_eq!(team.bob.drive_names(), ["Bob's"]);
}

#[test]
fn inviting_an_email_nobody_has_or_that_isnt_set_up_succeeds_the_same_and_adds_nobody() {
    let team = Team::new();
    let dave = team
        .alice
        .directory
        .another_account("user_dave", "dave@example.com");

    let invited = [
        team.alice.invite(&team.acme.id, "nobody@example.com"),
        team.alice.invite(&team.acme.id, "dave@example.com"),
        team.alice.invite(&team.acme.id, "bob@example.com"),
    ];
    for result in invited {
        assert!(result.is_ok(), "{:#}", result.unwrap_err());
    }
    assert_eq!(dave.invitations().unwrap().len(), 1);
    assert_eq!(
        team.bob.workspaces().len(),
        1,
        "Bob joins only by accepting"
    );
}

#[test]
fn a_member_who_isnt_an_admin_cant_invite_members_or_make_agents() {
    let team = Team::new();
    team.add_bob();
    let carol = Mac::set_up(
        team.alice
            .directory
            .another_account("user_carol", "carol@example.com"),
        "Carol's",
    );
    let plans = team.bob.open("Plans");

    let added = team
        .bob
        .invite(&team.acme.id, "carol@example.com")
        .unwrap_err();
    let agent = agents::create(
        team.bob.directory.as_ref(),
        &team.bob.keys,
        "Bob's bot",
        &[(plans.drive.id, DriveAccess::ReadWrite)],
    )
    .unwrap_err();

    assert_eq!(workspace_error(&added), Some(&WorkspaceError::NotAdmin));
    assert_eq!(workspace_error(&agent), Some(&WorkspaceError::NotAdmin));
    assert!(carol.invitations().is_empty(), "Carol was not invited");
    assert!(
        agents::list(team.bob.directory.as_ref(), &team.bob.keys)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_admin_makes_an_agent_of_the_workspace_and_lists_it_with_the_personal_ones() {
    let team = Team::new();
    let plans = team.alice.open("Plans");
    let alices = team.alice.open("Alice's");

    let made = agents::create(
        team.alice.directory.as_ref(),
        &team.alice.keys,
        "CI sandbox",
        &[(plans.drive.id, DriveAccess::ReadOnly)],
    )
    .unwrap();
    agents::create(
        team.alice.directory.as_ref(),
        &team.alice.keys,
        "Own bot",
        &[(alices.drive.id, DriveAccess::ReadWrite)],
    )
    .unwrap();
    let mixed = agents::create(
        team.alice.directory.as_ref(),
        &team.alice.keys,
        "Both",
        &[
            (plans.drive.id, DriveAccess::ReadWrite),
            (alices.drive.id, DriveAccess::ReadWrite),
        ],
    )
    .unwrap_err();

    assert_eq!(made.agent.workspace_id, team.acme.id);
    let listed = agents::list(team.alice.directory.as_ref(), &team.alice.keys).unwrap();
    let mut names: Vec<_> = listed
        .iter()
        .map(|a| (a.name.as_str(), a.workspace_id.as_str()))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            ("CI sandbox", team.acme.id.as_str()),
            ("Own bot", "user_alice")
        ]
    );
    assert_eq!(
        mixed.downcast_ref::<AgentError>(),
        Some(&AgentError::SeveralWorkspaces)
    );
    let sandbox = team.alice.directory.as_agent(made.token.api_key());
    let reached = agents::drives(&sandbox, &made.token).unwrap();
    assert_eq!(reached[0].name, "Plans");
}

#[test]
fn no_workspace_is_made_while_clerk_lets_nobody_make_one() {
    let alice = Mac::set_up(FakeDirectory::for_user("user_alice"), "Alice's");
    alice.directory.set_workspaces_off(true);

    let made = workspaces::create(alice.directory.as_ref(), &alice.keys, "Acme").unwrap_err();

    assert_eq!(workspace_error(&made), Some(&WorkspaceError::WorkspacesOff));
    let listed = drives::list(alice.directory.as_ref(), &alice.keys).unwrap();
    assert!(!listed.can_create_workspaces);
    assert_eq!(listed.workspaces.len(), 1);
}

#[test]
fn a_workspace_name_is_checked_before_anything_is_made() {
    let alice = Mac::set_up(FakeDirectory::for_user("user_alice"), "Alice's");

    let made = workspaces::create(alice.directory.as_ref(), &alice.keys, " Acme").unwrap_err();

    assert!(matches!(
        workspace_error(&made),
        Some(WorkspaceError::InvalidName { .. })
    ));
    assert_eq!(alice.workspaces().len(), 1);
}

#[test]
fn a_member_added_in_clerks_dashboard_waits_for_the_key_until_an_admins_app_lists_the_drives() {
    let team = Team::new();
    team.alice.directory.add_in_clerk(&team.acme.id, "user_bob");

    let bobs = drives::list(team.bob.directory.as_ref(), &team.bob.keys).unwrap();
    let made = drives::init(team.bob.directory.as_ref(), &team.bob.keys, "More");

    assert_eq!(
        bobs.drives
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["Bob's"]
    );
    assert_eq!(bobs.unopened, 0);
    assert!(made.is_ok(), "{:#}", made.unwrap_err());

    team.alice.workspaces();
    assert!(
        drives::list(team.bob.directory.as_ref(), &team.bob.keys)
            .unwrap()
            .drives
            .iter()
            .any(|d| d.name == "Plans")
    );
}

#[test]
fn a_drive_name_the_personal_workspace_has_is_free_in_a_shared_workspace() {
    let team = Team::new();
    team.add_bob();
    let bob = &team.bob;

    let made = drives::create(bob.directory.as_ref(), &bob.keys, &team.acme.id, "Bob's").unwrap();

    assert_eq!(made.workspace_id, team.acme.id);
    let personal = drives::open(bob.directory.as_ref(), &bob.keys, None, "bob-s").unwrap();
    let shared = drives::open(bob.directory.as_ref(), &bob.keys, Some("acme"), "bob-s").unwrap();
    assert_eq!(personal.workspace_id, "user_bob");
    assert_eq!(shared.drive.id, made.drive.id);
}

fn bob_with_two_docs() -> (Team, NamedDrive) {
    let team = Team::new();
    drives::init(team.bob.directory.as_ref(), &team.bob.keys, "Docs").unwrap();
    let acmes = drives::create(
        team.alice.directory.as_ref(),
        &team.alice.keys,
        &team.acme.id,
        "Docs",
    )
    .unwrap();
    team.add_bob();
    (team, acmes)
}

#[test]
fn a_slug_two_of_the_accounts_drives_have_opens_the_personal_drive_without_a_workspace() {
    let (team, acmes) = bob_with_two_docs();

    let opened = drives::open(team.bob.directory.as_ref(), &team.bob.keys, None, "docs").unwrap();

    assert_eq!(opened.workspace_id, "user_bob");
    assert_ne!(opened.drive.id, acmes.drive.id);
}

#[test]
fn naming_the_workspace_by_its_slug_or_id_opens_its_drive_with_that_slug() {
    let (team, acmes) = bob_with_two_docs();
    let bob = &team.bob;

    for workspace in ["acme", team.acme.id.as_str()] {
        let opened =
            drives::open(bob.directory.as_ref(), &bob.keys, Some(workspace), "docs").unwrap();
        assert_eq!(opened.drive.id, acmes.drive.id, "{workspace}");
    }
    for workspace in ["personal", "user_bob"] {
        let personal =
            drives::open(bob.directory.as_ref(), &bob.keys, Some(workspace), "docs").unwrap();
        assert_eq!(personal.workspace_id, "user_bob", "{workspace}");
    }
}

#[test]
fn a_slug_only_shared_workspaces_have_opens_only_with_the_workspace_named() {
    let team = Team::new();
    let lab = workspaces::create(team.alice.directory.as_ref(), &team.alice.keys, "Lab").unwrap();
    let alice = &team.alice;
    let labs = drives::create(alice.directory.as_ref(), &alice.keys, &lab.id, "Data").unwrap();
    let carol = Mac::set_up(
        alice
            .directory
            .another_account("user_carol", "carol@example.com"),
        "Carol's",
    );
    alice.invite(&team.acme.id, "carol@example.com").unwrap();
    carol.directory.accept_in_clerk(&team.acme.id).unwrap();
    alice.workspaces();
    let acmes =
        drives::create(carol.directory.as_ref(), &carol.keys, &team.acme.id, "Data").unwrap();

    let err = drives::open(alice.directory.as_ref(), &alice.keys, None, "data").unwrap_err();
    let in_lab = drives::open(alice.directory.as_ref(), &alice.keys, Some("lab"), "data").unwrap();
    let in_acme =
        drives::open(alice.directory.as_ref(), &alice.keys, Some("acme"), "data").unwrap();

    assert!(
        matches!(
            err.downcast_ref::<ReferenceError>(),
            Some(ReferenceError::NoMatch { kind: Kind::Drive, reference, .. }) if reference == "data"
        ),
        "{err:#}"
    );
    assert_eq!(in_lab.drive.id, labs.drive.id);
    assert_eq!(in_acme.drive.id, acmes.drive.id);
}

#[test]
fn naming_a_workspace_the_account_isnt_in_or_without_that_drive_opens_nothing() {
    let (team, _) = bob_with_two_docs();
    let bob = &team.bob;

    let unknown = drives::open(bob.directory.as_ref(), &bob.keys, Some("nope"), "docs");
    let missing = drives::open(bob.directory.as_ref(), &bob.keys, Some("acme"), "bob-s");

    assert!(matches!(
        unknown.unwrap_err().downcast_ref::<ReferenceError>(),
        Some(ReferenceError::NoMatch { kind: Kind::Workspace, reference, .. }) if reference == "nope"
    ),);
    assert!(matches!(
        missing.unwrap_err().downcast_ref::<ReferenceError>(),
        Some(ReferenceError::NoMatch { kind: Kind::Drive, reference, .. }) if reference == "bob-s"
    ),);
}
