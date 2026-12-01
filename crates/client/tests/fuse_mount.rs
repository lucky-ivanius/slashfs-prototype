#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slashfs_client::drives::{self, DriveDirectory, NamedDrive};
use slashfs_client::linux::{self, FuseMounts};
use slashfs_client::mount::{self, MountEnv, MountEvent, MountHandle, MountOptions, MountPhase};
use slashfs_client::testing::{FakeDirectory, MemorySecrets};
use slashfs_core::CommitConfig;
use slashfs_core::storage::fake::FakeStorage;

struct Sandbox {
    env: Arc<MountEnv<FuseMounts>>,
    home: tempfile::TempDir,
    _sockets: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let sockets = tempfile::tempdir().unwrap();
        let mut env = linux::mount_env().unwrap();
        env.status_dir = sockets.path().join("slashfs");
        env.timings.commit = CommitConfig {
            idle: Duration::from_secs(60),
            ..CommitConfig::default()
        };
        Self {
            env: Arc::new(env),
            home: tempfile::tempdir().unwrap(),
            _sockets: sockets,
        }
    }

    fn mountpoint(&self) -> PathBuf {
        self.home.path().join("Drive")
    }
}

struct World {
    net: Arc<FakeStorage>,
    directory: Arc<FakeDirectory>,
    drive: NamedDrive,
}

impl World {
    fn new() -> Self {
        let directory = Arc::new(FakeDirectory::default());
        let keys = Arc::new(MemorySecrets::default()).master_keys();
        let drive = drives::init(directory.as_ref(), &keys, "Drive").unwrap();
        Self {
            net: Arc::new(FakeStorage::default()),
            directory,
            drive,
        }
    }

    fn mount(
        &self,
        sandbox: &Sandbox,
        events: Arc<std::sync::Mutex<Vec<MountEvent>>>,
    ) -> MountHandle {
        let handle = mount::start(
            &sandbox.env,
            Arc::clone(&self.net),
            Arc::clone(&self.directory) as Arc<dyn DriveDirectory>,
            self.drive.clone(),
            MountOptions::new(sandbox.mountpoint()),
            move |event| events.lock().unwrap().push(event),
        )
        .unwrap();
        let give_up = Instant::now() + Duration::from_secs(10);
        while handle.control().phase() != MountPhase::Serving {
            assert!(Instant::now() < give_up, "{:?}", handle.status());
            std::thread::sleep(Duration::from_millis(10));
        }
        handle
    }

    fn head(&self) -> Option<slashfs_core::Head> {
        self.directory.drives()[0].head
    }
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's client-linux job"]
fn a_drive_unmounted_from_another_process_commits_first_and_reads_back_after_a_remount() {
    let (world, sandbox) = (World::new(), Sandbox::new());
    let events = Arc::default();
    let handle = world.mount(&sandbox, Arc::clone(&events));
    std::fs::write(sandbox.mountpoint().join("a.txt"), b"hello").unwrap();

    let mounted = mount::find_mounted(&sandbox.env, &sandbox.mountpoint())
        .unwrap()
        .expect("the Drive is in the mount table");
    let status = mount::query(&sandbox.env, &mounted)
        .unwrap()
        .expect("it answers");
    assert_eq!((status.drive.as_str(), status.pending_bytes), ("Drive", 5));
    mount::unmount(&sandbox.env, &mounted, false, |_| {}).unwrap();

    assert!(world.head().is_some(), "Committed before unmount returned");
    assert!(mount::mounted_drives(&sandbox.env).unwrap().is_empty());
    handle.wait().unwrap();
    assert!(events.lock().unwrap().contains(&MountEvent::AllCommitted));

    let handle = world.mount(&sandbox, Arc::default());
    assert_eq!(
        std::fs::read(sandbox.mountpoint().join("a.txt")).unwrap(),
        b"hello"
    );
    handle.control().unmount(false).unwrap();
    handle.wait().unwrap();
}

#[test]
#[ignore = "mounts with FUSE; run by hand or in CI's client-linux job"]
fn a_drive_the_user_unmounts_with_the_system_tools_commits_what_was_saved() {
    let (world, sandbox) = (World::new(), Sandbox::new());
    let handle = world.mount(&sandbox, Arc::default());
    std::fs::write(sandbox.mountpoint().join("b.txt"), b"saved").unwrap();

    slashfs_fuse_unmount(&sandbox.mountpoint());

    handle.wait().unwrap();
    assert!(world.head().is_some());
}

fn slashfs_fuse_unmount(mountpoint: &std::path::Path) {
    // SAFETY: geteuid cannot fail and touches no memory.
    let tool = if unsafe { libc::geteuid() } == 0 {
        vec!["umount"]
    } else {
        vec!["fusermount3", "-u"]
    };
    let status = std::process::Command::new(tool[0])
        .args(&tool[1..])
        .arg(mountpoint)
        .status()
        .unwrap();
    assert!(status.success());
}
