//! Tests for the NFS adapter (issue #6). They call the `NFSFileSystem` methods directly,
//! with no socket and no mount, against a Drive seeded into the in-RAM fake 0G.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nfsserve::nfs::{ftype3, nfsstat3, sattr3};
use nfsserve::vfs::{NFSFileSystem, VFSCapabilities};
use slashfs_core::reader::{DriveReader, ReaderConfig};
use slashfs_core::storage::{Storage, TxSeq, fake::FakeStorage};
use slashfs_core::{Drive, SourceDir, seed};
use slashfs_nfs::DriveFs;

/// The fake 0G, with a switch that makes every read hang for longer than the deadline.
#[derive(Default)]
struct Store {
    inner: FakeStorage,
    hang: AtomicBool,
}

impl Storage for Store {
    fn commit(
        &self,
        drive_id: &[u8; 32],
        packs: &[slashfs_core::pack::Pack],
    ) -> slashfs_core::Result<Vec<TxSeq>> {
        self.inner.commit(drive_id, packs)
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> slashfs_core::Result<Vec<u8>> {
        if self.hang.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(1));
        }
        self.inner.read_range(tx_seq, offset, length)
    }
}

const HELLO: &[u8] = b"Hello from a slashfs Drive.\n";

fn drive() -> (Arc<Store>, DriveFs<Store>) {
    let mut docs = SourceDir::new();
    docs.insert_file("notes.txt", b"notes".to_vec());
    let mut root = SourceDir::new();
    root.insert_file("hello.txt", HELLO.to_vec());
    root.insert_dir("docs", docs);
    for i in 0..5 {
        root.insert_file(format!("file-{i}.txt"), vec![b'x'; i]);
    }
    let store = Arc::new(Store::default());
    let drive = Drive::generate();
    let head = seed(store.as_ref(), &drive, &root, None).expect("seed");
    let config = ReaderConfig {
        fetch_timeout: Duration::from_millis(200),
        ..ReaderConfig::default()
    };
    let reader = DriveReader::new(Arc::clone(&store), &drive, head, config);
    (store, DriveFs::new(Arc::new(reader)))
}

/// The error code of a failed call, since `nfsserve`'s enums have no `PartialEq`.
fn err<T>(result: Result<T, nfsstat3>) -> Option<u32> {
    result.err().map(|s| s as u32)
}

fn code(status: nfsstat3) -> Option<u32> {
    Some(status as u32)
}

fn name(n: &str) -> nfsserve::nfs::filename3 {
    n.as_bytes().into()
}

#[tokio::test]
async fn a_file_can_be_looked_up_and_read() {
    let (_, fs) = drive();
    let id = fs
        .lookup(fs.root_dir(), &name("hello.txt"))
        .await
        .expect("lookup");

    let attr = fs.getattr(id).await.expect("getattr");
    assert!(matches!(attr.ftype, ftype3::NF3REG));
    assert_eq!(attr.size, HELLO.len() as u64);
    assert_eq!(attr.mode, 0o444);
    assert_eq!(attr.fileid, id);

    assert_eq!(
        fs.read(id, 0, 1024 * 1024).await.expect("read"),
        (HELLO.to_vec(), true)
    );
    assert_eq!(
        fs.read(id, 6, 4).await.expect("read"),
        (b"from".to_vec(), false)
    );
}

#[tokio::test]
async fn files_and_folders_report_zero_bytes_used_on_disk() {
    // Finder's "on disk" figure for an NFS file is the server's `used` value. A Drive
    // stores nothing on the Mac's disk, so it is 0 whatever the file's size (SPEC §8).
    let (_, fs) = drive();
    let hello = fs.lookup(fs.root_dir(), &name("hello.txt")).await.unwrap();

    let file = fs.getattr(hello).await.expect("file attr");
    assert_eq!(file.size, HELLO.len() as u64);
    assert_eq!(file.used, 0);

    let listed = fs.readdir(fs.root_dir(), 0, 100).await.expect("readdir");
    assert!(listed.entries.iter().all(|e| e.attr.used == 0));
}

#[tokio::test]
async fn folders_are_read_only_directories() {
    let (_, fs) = drive();
    let root = fs.getattr(fs.root_dir()).await.expect("root attr");
    assert!(matches!(root.ftype, ftype3::NF3DIR));
    assert_eq!(root.mode, 0o555);

    let docs = fs
        .lookup(fs.root_dir(), &name("docs"))
        .await
        .expect("lookup docs");
    assert_eq!(fs.lookup(docs, &name(".")).await.ok(), Some(docs));
    assert_eq!(fs.lookup(docs, &name("..")).await.ok(), Some(fs.root_dir()));
    assert!(fs.lookup(docs, &name("notes.txt")).await.is_ok());
}

#[tokio::test]
async fn missing_names_and_wrong_kinds_get_the_matching_nfs_errors() {
    let (_, fs) = drive();
    let hello = fs.lookup(fs.root_dir(), &name("hello.txt")).await.unwrap();
    let docs = fs.lookup(fs.root_dir(), &name("docs")).await.unwrap();

    assert_eq!(
        err(fs.lookup(fs.root_dir(), &name(".DS_Store")).await),
        code(nfsstat3::NFS3ERR_NOENT)
    );
    assert_eq!(
        err(fs.lookup(hello, &name("x")).await),
        code(nfsstat3::NFS3ERR_NOTDIR)
    );
    assert_eq!(
        err(fs.read(docs, 0, 10).await),
        code(nfsstat3::NFS3ERR_ISDIR)
    );
    assert_eq!(err(fs.getattr(9_999).await), code(nfsstat3::NFS3ERR_STALE));
}

#[tokio::test]
async fn every_change_is_refused_as_a_read_only_file_system() {
    let (_, fs) = drive();
    let root = fs.root_dir();
    let hello = fs.lookup(root, &name("hello.txt")).await.unwrap();

    assert!(matches!(fs.capabilities(), VFSCapabilities::ReadOnly));
    let rofs = code(nfsstat3::NFS3ERR_ROFS);
    assert_eq!(err(fs.write(hello, 0, b"x").await), rofs);
    assert_eq!(err(fs.setattr(hello, sattr3::default()).await), rofs);
    assert_eq!(
        err(fs.create(root, &name("new"), sattr3::default()).await),
        rofs
    );
    assert_eq!(err(fs.create_exclusive(root, &name("new")).await), rofs);
    assert_eq!(err(fs.mkdir(root, &name("new")).await), rofs);
    assert_eq!(err(fs.remove(root, &name("hello.txt")).await), rofs);
    assert_eq!(
        err(fs.rename(root, &name("hello.txt"), root, &name("b")).await),
        rofs
    );
    assert_eq!(
        err(fs
            .symlink(
                root,
                &name("l"),
                &b"hello.txt".as_slice().into(),
                &sattr3::default()
            )
            .await),
        rofs
    );
}

#[tokio::test]
async fn a_folder_lists_in_pages() {
    let (_, fs) = drive();
    let root = fs.root_dir();

    let first = fs.readdir(root, 0, 3).await.expect("first page");
    assert_eq!(first.entries.len(), 3);
    assert!(!first.end);
    let rest = fs
        .readdir(root, first.entries.last().unwrap().fileid, 100)
        .await
        .expect("second page");
    assert!(rest.end);

    let mut names: Vec<String> = first
        .entries
        .iter()
        .chain(&rest.entries)
        .map(|e| String::from_utf8(e.name.0.clone()).unwrap())
        .collect();
    names.sort();
    let mut want = vec![
        "docs",
        "hello.txt",
        "file-0.txt",
        "file-1.txt",
        "file-2.txt",
        "file-3.txt",
        "file-4.txt",
    ];
    want.sort_unstable();
    assert_eq!(names, want);

    let hello = first
        .entries
        .iter()
        .chain(&rest.entries)
        .find(|e| e.name.0 == b"hello.txt")
        .unwrap();
    assert_eq!(hello.attr.size, HELLO.len() as u64);
}

#[tokio::test]
async fn fsinfo_advertises_one_mib_reads() {
    let (_, fs) = drive();
    let info = fs.fsinfo(fs.root_dir()).await.expect("fsinfo");
    assert_eq!(info.rtpref, 1024 * 1024);
    assert_eq!(info.rtmax, 1024 * 1024);
}

#[tokio::test]
async fn a_read_0g_does_not_answer_in_time_fails_with_an_io_error() {
    let (store, fs) = drive();
    let hello = fs.lookup(fs.root_dir(), &name("hello.txt")).await.unwrap();

    store.hang.store(true, Ordering::SeqCst);
    let started = std::time::Instant::now();
    let result = fs.read(hello, 0, 10).await;

    assert_eq!(err(result), code(nfsstat3::NFS3ERR_IO));
    assert!(started.elapsed() < Duration::from_millis(800));
}
