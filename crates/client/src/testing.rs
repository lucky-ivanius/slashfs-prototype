//! In-memory stand-ins for the Relayer and the secret store, for tests. They let a front
//! end, or this crate's own tests, exercise sign-in and Drives with no Keychain and no
//! network.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{Result, anyhow};
use slashfs_core::Head;
use slashfs_core::lease::{LeaseClaim, LeaseHolder, LeaseStatus};
use slashfs_core::relayer::{DriveListing, DriveRecord, RelayerError};

use crate::drives::DriveDirectory;
use crate::keys::MasterKeys;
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
}

/// A Drive's Writer Lease, as the Relayer keeps it.
#[derive(Clone, Copy, Debug)]
struct FakeLease {
    holder: LeaseHolder,
    /// The device waiting to take it over.
    take_over: Option<LeaseHolder>,
}

/// One account's Drives, kept the way the Relayer keeps them. Writer Leases never
/// expire here.
#[derive(Debug)]
pub struct FakeDirectory {
    user_id: String,
    drives: Mutex<Vec<DriveRecord>>,
    leases: Mutex<HashMap<[u8; 32], FakeLease>>,
    /// How many claims of a Writer Lease there have been, renewals included.
    claims: AtomicUsize,
    /// How many of the next `create` calls fail as if the Relayer were down.
    pub failing_creates: Mutex<usize>,
}

impl Default for FakeDirectory {
    fn default() -> Self {
        Self::for_user(TEST_USER)
    }
}

impl FakeDirectory {
    /// The Drives of the account `user_id`, which has none yet.
    #[must_use]
    pub fn for_user(user_id: &str) -> Self {
        Self {
            user_id: user_id.to_string(),
            drives: Mutex::default(),
            leases: Mutex::default(),
            claims: AtomicUsize::new(0),
            failing_creates: Mutex::new(0),
        }
    }

    /// Every Drive the account has, as the Relayer keeps it.
    #[must_use]
    pub fn drives(&self) -> Vec<DriveRecord> {
        lock(&self.drives).clone()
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
    fn list(&self) -> Result<DriveListing> {
        Ok(DriveListing {
            user_id: self.user_id.clone(),
            drives: self.drives(),
        })
    }

    fn create(&self, drive_id: &[u8; 32], wrapped_key: &[u8]) -> Result<()> {
        {
            let mut failing = lock(&self.failing_creates);
            if *failing > 0 {
                *failing -= 1;
                return Err(anyhow!("the Relayer is unreachable"));
            }
        }
        let mut drives = lock(&self.drives);
        if drives.iter().any(|d| d.drive_id == *drive_id) {
            return Err(RelayerError::DriveExists("taken".into()).into());
        }
        drives.push(DriveRecord {
            drive_id: *drive_id,
            wrapped_key: wrapped_key.to_vec(),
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
            .ok_or_else(|| RelayerError::DriveNotFound("no such Drive".into()))?;
        if self.lease_holder(drive_id) != Some(*holder) {
            return Err(RelayerError::NotLeaseHolder("not the Writer Lease holder".into()).into());
        }
        if drive.head != expected {
            return Err(RelayerError::HeadMoved {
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
            .ok_or_else(|| RelayerError::DriveNotFound("no such Drive".into()))?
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
