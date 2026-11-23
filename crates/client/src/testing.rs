//! In-memory stand-ins for the Coordinator, the secret store, the record store, the mount
//! adapter and memory pressure, for tests. They let a front end, or this crate's own
//! tests, exercise sign-in, Drives and mounts with no Keychain, no network and no real
//! mount.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use slashfs_core::coordinator::{CoordinatorError, DriveRecord, NewDrive, WorkspaceRecord};
use slashfs_core::lease::{LeaseClaim, LeaseHolder, LeaseStatus};
use slashfs_core::view::{DriveView, ROOT};
use slashfs_core::{Head, Storage};

use crate::drives::{DriveDirectory, Listing};
use crate::keys::MasterKeys;
use crate::memory::{MemoryPressure, MemoryPressureSignal};
use crate::mount::{MountAdapter, MountedAt, MountedDrive, ServedMount, Serving};
use crate::records::RecordStore;
use crate::secrets::{SecretKind, SecretStore};
use crate::sign_in::{self, ClerkApp, Session};

/// The account [`FakeDirectory::default`] signs in as.
pub const TEST_USER: &str = "user_test";

/// Locks `mutex`, even if a test thread panicked while holding it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A secret store in memory, as a Keychain would keep the secrets.
#[derive(Debug, Default)]
pub struct MemorySecrets(Mutex<HashMap<(SecretKind, String), Vec<u8>>>);

impl MemorySecrets {
    /// The Master Keys this store keeps for a Clerk app nobody signs in to for real.
    #[must_use]
    pub fn master_keys(self: &Arc<Self>) -> MasterKeys {
        let app = ClerkApp {
            issuer: "https://clerk.slashfs.invalid".to_string(),
            client_id: "slashfs-test".to_string(),
        };
        MasterKeys::for_app(&app, Arc::clone(self) as Arc<dyn SecretStore>)
    }

    /// Keeps `session` as `app`'s session, as signing in would.
    ///
    /// # Panics
    ///
    /// Panics if the session can't be encoded.
    pub fn sign_in(&self, app: &ClerkApp, session: &Session) {
        sign_in::save_session(app, self, session).expect("a session encodes");
    }

    /// `app`'s session, if the store keeps one.
    ///
    /// # Panics
    ///
    /// Panics if the stored session is unreadable.
    #[must_use]
    pub fn session(&self, app: &ClerkApp) -> Option<Session> {
        sign_in::load_session(app, self).expect("the stored session is readable")
    }

    /// Deletes every secret, as when the Keychain items are deleted.
    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}

impl SecretStore for MemorySecrets {
    fn load(&self, kind: SecretKind, account: &str) -> Result<Option<Vec<u8>>> {
        Ok(lock(&self.0).get(&(kind, account.to_string())).cloned())
    }

    fn save(&self, kind: SecretKind, account: &str, secret: &[u8]) -> Result<()> {
        lock(&self.0).insert((kind, account.to_string()), secret.to_vec());
        Ok(())
    }

    fn delete(&self, kind: SecretKind, account: &str) -> Result<()> {
        lock(&self.0).remove(&(kind, account.to_string()));
        Ok(())
    }

    fn delete_all(&self, kind: SecretKind) -> Result<()> {
        lock(&self.0).retain(|(kept, _), _| *kept != kind);
        Ok(())
    }
}

/// A Drive's Writer Lease, as the Coordinator keeps it.
#[derive(Clone, Copy, Debug)]
struct FakeLease {
    holder: LeaseHolder,
    /// The device waiting to take it over.
    take_over: Option<LeaseHolder>,
}

/// One account's public key, personal Workspace and Drives, kept the way the Coordinator
/// keeps them. Writer Leases never expire here.
#[derive(Debug)]
pub struct FakeDirectory {
    user_id: String,
    account_key: Mutex<Option<[u8; 32]>>,
    workspaces: Mutex<Vec<WorkspaceRecord>>,
    drives: Mutex<Vec<DriveRecord>>,
    leases: Mutex<HashMap<[u8; 32], FakeLease>>,
    /// How many claims of a Writer Lease there have been, renewals included.
    claims: AtomicUsize,
    /// How many of the next `create` calls fail as if the Coordinator were down.
    pub failing_creates: Mutex<usize>,
}

impl Default for FakeDirectory {
    fn default() -> Self {
        Self::for_user(TEST_USER)
    }
}

impl FakeDirectory {
    /// The account `user_id`, which is not set up yet: it has no public key, no personal
    /// Workspace and no Drives.
    #[must_use]
    pub fn for_user(user_id: &str) -> Self {
        Self {
            user_id: user_id.to_string(),
            account_key: Mutex::default(),
            workspaces: Mutex::default(),
            drives: Mutex::default(),
            leases: Mutex::default(),
            claims: AtomicUsize::new(0),
            failing_creates: Mutex::new(0),
        }
    }

    /// Every Drive the account has, as the Coordinator keeps it.
    #[must_use]
    pub fn drives(&self) -> Vec<DriveRecord> {
        lock(&self.drives).clone()
    }

    /// The account's public key, once a Mac has stored it.
    #[must_use]
    pub fn account_key(&self) -> Option<[u8; 32]> {
        *lock(&self.account_key)
    }

    /// The account's Workspaces that are set up, as the Coordinator keeps them.
    #[must_use]
    pub fn workspaces(&self) -> Vec<WorkspaceRecord> {
        lock(&self.workspaces).clone()
    }

    /// Lists `record` among the account's Drives as it is, as a Coordinator that made it up
    /// or moved it would.
    pub fn plant(&self, record: DriveRecord) {
        lock(&self.drives).push(record);
    }

    /// Who holds a Drive's Writer Lease.
    #[must_use]
    pub fn lease_holder(&self, drive_id: &[u8; 32]) -> Option<LeaseHolder> {
        lock(&self.leases).get(drive_id).map(|l| l.holder)
    }

    /// How many claims of a Writer Lease there have been, renewals included.
    #[must_use]
    pub fn lease_claims(&self) -> usize {
        self.claims.load(Ordering::SeqCst)
    }

    /// Gives a Drive's Writer Lease to another device, as a mount on another Mac would
    /// take it.
    pub fn lease_to_another_device(&self, drive_id: &[u8; 32]) {
        let lease = FakeLease {
            holder: LeaseHolder::generate(),
            take_over: None,
        };
        lock(&self.leases).insert(*drive_id, lease);
    }

    /// Moves a Drive's Head as another Commit would, whoever holds the Writer Lease.
    ///
    /// # Panics
    ///
    /// Panics if the account has no Drive `drive_id`.
    pub fn move_behind_the_clients_back(&self, drive_id: &[u8; 32], head: Head) {
        let mut drives = lock(&self.drives);
        let drive = drives
            .iter_mut()
            .find(|d| d.drive_id == *drive_id)
            .expect("the account has this Drive");
        drive.head = Some(head);
    }
}

impl DriveDirectory for FakeDirectory {
    fn list(&self) -> Result<Listing> {
        Ok(Listing {
            user_id: self.user_id.clone(),
            workspaces: self.workspaces(),
            drives: self.drives(),
        })
    }

    fn set_account_key(&self, public_key: &[u8; 32]) -> Result<()> {
        let mut stored = lock(&self.account_key);
        match *stored {
            None => *stored = Some(*public_key),
            Some(key) if key == *public_key => {}
            Some(_) => {
                return Err(CoordinatorError::AccountKeyExists("another Master Key".into()).into());
            }
        }
        Ok(())
    }

    fn create_personal_workspace(&self, wrapped_key: &[u8]) -> Result<()> {
        let mut workspaces = lock(&self.workspaces);
        match workspaces.iter().find(|w| w.personal) {
            None => workspaces.push(WorkspaceRecord {
                workspace_id: self.user_id.clone(),
                personal: true,
                generation: 1,
                wrapped_key: wrapped_key.to_vec(),
            }),
            Some(w) if w.wrapped_key == wrapped_key => {}
            Some(_) => {
                return Err(CoordinatorError::WorkspaceExists("another key".into()).into());
            }
        }
        Ok(())
    }

    fn create(&self, drive: &NewDrive) -> Result<()> {
        {
            let mut failing = lock(&self.failing_creates);
            if *failing > 0 {
                *failing -= 1;
                return Err(anyhow!("the Coordinator is unreachable"));
            }
        }
        let generation = self
            .workspaces()
            .into_iter()
            .find(|w| w.workspace_id == drive.workspace_id)
            .map(|w| w.generation);
        match generation {
            None => bail!("you have no Workspace with ID {}", drive.workspace_id),
            Some(g) if g != drive.generation => {
                bail!("the Drive Key was wrapped for another Drive Key Generation")
            }
            Some(_) => {}
        }
        let mut drives = lock(&self.drives);
        if drives.iter().any(|d| d.drive_id == drive.drive_id) {
            return Err(CoordinatorError::DriveExists("taken".into()).into());
        }
        drives.push(DriveRecord {
            workspace_id: drive.workspace_id.clone(),
            drive_id: drive.drive_id,
            generation: drive.generation,
            wrapped_key: drive.wrapped_key.clone(),
            head: None,
        });
        Ok(())
    }

    fn move_head(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
        expected: Option<Head>,
        head: Head,
    ) -> Result<()> {
        let mut drives = lock(&self.drives);
        let drive = drives
            .iter_mut()
            .find(|d| d.drive_id == *drive_id)
            .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()))?;
        if self.lease_holder(drive_id) != Some(*holder) {
            return Err(
                CoordinatorError::NotLeaseHolder("not the Writer Lease holder".into()).into(),
            );
        }
        if drive.head != expected {
            return Err(CoordinatorError::HeadMoved {
                current: drive.head,
            }
            .into());
        }
        drive.head = Some(head);
        Ok(())
    }

    fn claim_lease(
        &self,
        drive_id: &[u8; 32],
        holder: &LeaseHolder,
        take_over: bool,
    ) -> Result<LeaseClaim> {
        let head = self
            .drives()
            .into_iter()
            .find(|d| d.drive_id == *drive_id)
            .ok_or_else(|| CoordinatorError::DriveNotFound("no such Drive".into()))?
            .head;
        self.claims.fetch_add(1, Ordering::SeqCst);
        // Leases never expire here, so the holder always has the full time left.
        let expires_in = Duration::from_secs(120);
        let mut leases = lock(&self.leases);
        let status = match leases.get_mut(drive_id) {
            Some(lease) if lease.holder != *holder => {
                if take_over {
                    lease.take_over = Some(*holder);
                    LeaseStatus::Waiting { expires_in }
                } else {
                    LeaseStatus::Elsewhere { expires_in }
                }
            }
            Some(lease) => LeaseStatus::Held {
                hand_over: lease.take_over.is_some(),
            },
            None => {
                let lease = FakeLease {
                    holder: *holder,
                    take_over: None,
                };
                leases.insert(*drive_id, lease);
                LeaseStatus::Held { hand_over: false }
            }
        };
        Ok(LeaseClaim { status, head })
    }

    fn release_lease(&self, drive_id: &[u8; 32], holder: &LeaseHolder) -> Result<()> {
        let mut leases = lock(&self.leases);
        if let Some(&lease) = leases.get(drive_id)
            && lease.holder == *holder
        {
            match lease.take_over {
                Some(next) => {
                    let handed = FakeLease {
                        holder: next,
                        take_over: None,
                    };
                    leases.insert(*drive_id, handed);
                }
                None => {
                    leases.remove(drive_id);
                }
            }
        }
        Ok(())
    }
}

/// Records in memory, as a folder of files would keep them.
#[derive(Debug, Default)]
pub struct MemoryRecords(Mutex<HashMap<String, Vec<u8>>>);

impl MemoryRecords {
    /// The names of the records kept.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = lock(&self.0).keys().cloned().collect();
        names.sort();
        names
    }
}

impl RecordStore for MemoryRecords {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(lock(&self.0).get(name).cloned())
    }

    fn save(&self, name: &str, record: &[u8]) -> Result<()> {
        lock(&self.0).insert(name.to_string(), record.to_vec());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<()> {
        lock(&self.0).remove(name);
        Ok(())
    }
}

/// A memory-pressure level a test sets.
#[derive(Debug, Default)]
pub struct FakeMemoryPressure(Mutex<MemoryPressure>);

impl FakeMemoryPressure {
    /// Sets the level the device reports from now on.
    pub fn set(&self, level: MemoryPressure) {
        *lock(&self.0) = level;
    }
}

impl MemoryPressureSignal for FakeMemoryPressure {
    fn level(&self) -> Option<MemoryPressure> {
        Some(*lock(&self.0))
    }
}

/// Saves a file into a served Drive, as an app would through the mount.
type Saver = Arc<dyn Fn(&str, &[u8]) -> Result<()> + Send + Sync>;

/// Reads a whole file of a served Drive, as an app would through the mount.
type Reader = Arc<dyn Fn(&str) -> Result<Vec<u8>> + Send + Sync>;

/// One mount the fake mount table lists.
struct FakeMount {
    tag: String,
    read_only: bool,
    /// How apps save into it, while a server serves it. `None` for a mount left by a
    /// server that stopped.
    saver: Option<Saver>,
    /// How apps read from it, while a server serves it.
    reader: Option<Reader>,
}

/// The mount table and the mount adapter, in memory. A served Drive takes saves through
/// [`save`](Self::save), and leaves the table when unmounted, as by Eject in Finder.
#[derive(Default)]
pub struct FakeMounts {
    mounts: Mutex<HashMap<PathBuf, FakeMount>>,
    /// Whether files are open on every mount, so only a forced unmount succeeds.
    busy: AtomicBool,
}

impl std::fmt::Debug for FakeMounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mounted: Vec<PathBuf> = lock(&self.mounts).keys().cloned().collect();
        f.debug_struct("FakeMounts")
            .field("mounted", &mounted)
            .finish_non_exhaustive()
    }
}

impl FakeMounts {
    /// Saves `content` as the file `name` at the top of the Drive mounted at
    /// `mountpoint`, as an app would.
    ///
    /// # Errors
    ///
    /// Returns an error if nothing serves a Drive there, or the Drive refuses the save, as
    /// a read-only one does.
    pub fn save(&self, mountpoint: &Path, name: &str, content: &[u8]) -> Result<()> {
        let saver = lock(&self.mounts)
            .get(&canonical(mountpoint))
            .and_then(|m| m.saver.clone())
            .ok_or_else(|| anyhow!("no Drive is served at {}", mountpoint.display()))?;
        saver(name, content)
    }

    /// The whole content of the file `name` at the top of the Drive mounted at
    /// `mountpoint`, as an app would read it.
    ///
    /// # Errors
    ///
    /// Returns an error if nothing serves a Drive there, or it has no such file.
    pub fn read(&self, mountpoint: &Path, name: &str) -> Result<Vec<u8>> {
        let reader = lock(&self.mounts)
            .get(&canonical(mountpoint))
            .and_then(|m| m.reader.clone())
            .ok_or_else(|| anyhow!("no Drive is served at {}", mountpoint.display()))?;
        reader(name)
    }

    /// Whether a Drive is mounted at `mountpoint`, and if so whether it is read-only.
    #[must_use]
    pub fn read_only(&self, mountpoint: &Path) -> Option<bool> {
        lock(&self.mounts)
            .get(&canonical(mountpoint))
            .map(|m| m.read_only)
    }

    /// Unmounts the Drive at `mountpoint` from outside slashfs, as Eject in Finder does.
    pub fn eject(&self, mountpoint: &Path) {
        lock(&self.mounts).remove(&canonical(mountpoint));
    }

    /// Leaves a mount of the Drive with tag `tag` at `mountpoint` with no server behind it,
    /// as a Client killed while serving leaves it.
    pub fn leave_dead_mount(&self, mountpoint: &Path, tag: &str) {
        let mount = FakeMount {
            tag: tag.to_string(),
            read_only: false,
            saver: None,
            reader: None,
        };
        lock(&self.mounts).insert(canonical(mountpoint), mount);
    }

    /// Opens files on every mount, or closes them: while they are open, only a forced
    /// unmount succeeds.
    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::SeqCst);
    }
}

/// `path` as the mount table lists it: with its parent resolved.
fn canonical(path: &Path) -> PathBuf {
    match (path.parent().map(Path::canonicalize), path.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

/// A Drive [`FakeMounts`] serves.
pub struct FakeServed {
    mounts: Arc<FakeMounts>,
    mountpoint: PathBuf,
}

impl std::fmt::Debug for FakeServed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeServed")
            .field("mountpoint", &self.mountpoint)
            .finish_non_exhaustive()
    }
}

impl ServedMount for FakeServed {
    fn check(&mut self) -> Result<Serving> {
        let mounts = lock(&self.mounts.mounts);
        Ok(match mounts.get(&self.mountpoint) {
            Some(m) if m.saver.is_some() => Serving::Mounted,
            _ => Serving::Unmounted,
        })
    }
}

impl Drop for FakeServed {
    fn drop(&mut self) {
        // The server is gone, so nothing takes saves any more.
        if let Some(mount) = lock(&self.mounts.mounts).get_mut(&self.mountpoint) {
            mount.saver = None;
            mount.reader = None;
        }
    }
}

impl MountAdapter for Arc<FakeMounts> {
    type Served = FakeServed;

    fn serve<S: Storage + Send + Sync + 'static>(
        &self,
        view: Arc<DriveView<S>>,
        tag: &str,
        mountpoint: &Path,
        read_only: bool,
    ) -> Result<FakeServed> {
        let reader: Reader = {
            let view = Arc::clone(&view);
            Arc::new(move |name| {
                let file = view.lookup(ROOT, name)?;
                let size = view.getattr(file)?.size;
                let count = u32::try_from(size).map_err(|_| anyhow!("{name} is too big"))?;
                Ok(view.read(file, 0, count)?.0)
            })
        };
        let saver: Saver = Arc::new(move |name, content| {
            let file = view.create_file(ROOT, name, false)?;
            view.write(file.id, 0, content)?;
            Ok(())
        });
        let mountpoint = canonical(mountpoint);
        let mount = FakeMount {
            tag: tag.to_string(),
            read_only,
            saver: Some(saver),
            reader: Some(reader),
        };
        let mut mounts = lock(&self.mounts);
        if mounts.contains_key(&mountpoint) {
            bail!(
                "mount_nfs failed: something is mounted at {} already",
                mountpoint.display()
            );
        }
        mounts.insert(mountpoint.clone(), mount);
        Ok(FakeServed {
            mounts: Arc::clone(self),
            mountpoint,
        })
    }

    fn unmount(&self, mountpoint: &Path, force: bool) -> std::io::Result<()> {
        if self.busy.load(Ordering::SeqCst) && !force {
            return Err(std::io::Error::other("umount failed: Resource busy"));
        }
        match lock(&self.mounts).remove(&canonical(mountpoint)) {
            Some(_) => Ok(()),
            None => Err(std::io::Error::other(
                "umount failed: not currently mounted",
            )),
        }
    }

    fn drives(&self) -> std::io::Result<Vec<MountedDrive>> {
        let mut drives: Vec<MountedDrive> = lock(&self.mounts)
            .iter()
            .map(|(mountpoint, m)| MountedDrive {
                tag: m.tag.clone(),
                mountpoint: mountpoint.clone(),
            })
            .collect();
        drives.sort_by(|a, b| a.mountpoint.cmp(&b.mountpoint));
        Ok(drives)
    }

    fn mounted_at(&self, mountpoint: &Path) -> std::io::Result<Option<MountedAt>> {
        Ok(lock(&self.mounts).get(mountpoint).map(|m| MountedAt {
            source: format!("localhost:/slashfs-{}", m.tag),
            drive_tag: Some(m.tag.clone()),
        }))
    }
}
