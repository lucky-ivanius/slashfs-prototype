//! Tests for the NFS adapter (issues #6 and #9). They call the `NFSFileSystem` methods
//! directly, with no socket and no mount, against a Drive seeded into the in-RAM fake 0G.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use nfsserve::nfs::{ftype3, nfsstat3, nfstime3, sattr3, set_mtime, set_size3};
use nfsserve::vfs::{NFSFileSystem, VFSCapabilities};
use slashfs_core::storage::{Storage, TxSeq, fake::FakeStorage};
use slashfs_core::view::{DriveView, ReaderConfig};
use slashfs_core::{CommitConfig, Committer, Drive, Head, HeadStore, SourceDir, seed};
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
    let (store, _, fs) = drive_and_view();
    (store, fs)
}

/// [`drive`], with the view the file system serves.
fn drive_and_view() -> (Arc<Store>, Arc<DriveView<Store>>, DriveFs<Store>) {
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
    let view = Arc::new(DriveView::new(
        Arc::clone(&store),
        &drive,
        Some(head),
        config,
    ));
    (store, Arc::clone(&view), DriveFs::new(view))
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
    assert_eq!(attr.mode, 0o644);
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
async fn folders_are_directories() {
    let (_, fs) = drive();
    let root = fs.getattr(fs.root_dir()).await.expect("root attr");
    assert!(matches!(root.ftype, ftype3::NF3DIR));
    assert_eq!(root.mode, 0o755);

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

fn size(n: u64) -> sattr3 {
    sattr3 {
        size: set_size3::size(n),
        ..sattr3::default()
    }
}

#[tokio::test]
async fn a_new_file_is_created_written_and_read_back_before_any_commit() {
    let (store, fs) = drive();
    let root = fs.root_dir();
    assert!(matches!(fs.capabilities(), VFSCapabilities::ReadWrite));
    let commits = store.inner.commits().len();

    let (id, attr) = fs
        .create(root, &name("new.txt"), sattr3::default())
        .await
        .expect("create");
    assert!(matches!(attr.ftype, ftype3::NF3REG));
    assert_eq!(attr.size, 0);
    let written = fs.write(id, 0, b"saved").await.expect("write");
    assert_eq!(written.size, 5);

    assert_eq!(
        fs.read(id, 0, 100).await.unwrap(),
        (b"saved".to_vec(), true)
    );
    assert_eq!(fs.lookup(root, &name("new.txt")).await.ok(), Some(id));
    assert_eq!(
        store.inner.commits().len(),
        commits,
        "saving went to RAM only"
    );
}

#[tokio::test]
async fn overwriting_a_file_cuts_it_to_zero_then_writes_the_new_bytes() {
    // What `open(O_TRUNC)` and a write look like over NFS: SETATTR size 0, then WRITE.
    let (_, fs) = drive();
    let hello = fs.lookup(fs.root_dir(), &name("hello.txt")).await.unwrap();

    let cut = fs.setattr(hello, size(0)).await.expect("setattr");
    assert_eq!(cut.size, 0);
    fs.write(hello, 0, b"Bye.").await.expect("write");

    assert_eq!(
        fs.read(hello, 0, 100).await.unwrap(),
        (b"Bye.".to_vec(), true)
    );
}

#[tokio::test]
async fn a_write_moves_the_files_modification_time_and_setattr_can_set_it() {
    let (_, fs) = drive();
    let hello = fs.lookup(fs.root_dir(), &name("hello.txt")).await.unwrap();
    let before = fs.getattr(hello).await.unwrap().mtime;
    std::thread::sleep(Duration::from_millis(20));

    let after = fs.write(hello, 0, b"h").await.unwrap().mtime;
    assert!((after.seconds, after.nseconds) > (before.seconds, before.nseconds));

    let set = sattr3 {
        mtime: set_mtime::SET_TO_CLIENT_TIME(nfstime3 {
            seconds: 1_000_000_000,
            nseconds: 5,
        }),
        ..sattr3::default()
    };
    let mtime = fs.setattr(hello, set).await.unwrap().mtime;
    assert_eq!((mtime.seconds, mtime.nseconds), (1_000_000_000, 5));
}

#[tokio::test]
async fn folders_can_be_made_renamed_and_removed() {
    let (_, fs) = drive();
    let root = fs.root_dir();

    let (dir, attr) = fs.mkdir(root, &name("new")).await.expect("mkdir");
    assert!(matches!(attr.ftype, ftype3::NF3DIR));
    let (file, _) = fs
        .create(dir, &name("a.txt"), size(3))
        .await
        .expect("create with a size");
    assert_eq!(fs.read(file, 0, 10).await.unwrap(), (vec![0; 3], true));

    assert_eq!(
        err(fs.remove(root, &name("new")).await),
        code(nfsstat3::NFS3ERR_NOTEMPTY)
    );
    fs.rename(dir, &name("a.txt"), root, &name("b.txt"))
        .await
        .expect("rename");
    assert_eq!(fs.lookup(root, &name("b.txt")).await.ok(), Some(file));
    fs.remove(root, &name("new")).await.expect("rmdir");
    assert_eq!(
        err(fs.lookup(root, &name("new")).await),
        code(nfsstat3::NFS3ERR_NOENT)
    );
}

#[tokio::test]
async fn changes_that_cannot_be_made_get_the_matching_nfs_errors() {
    let (_, fs) = drive();
    let root = fs.root_dir();
    let docs = fs.lookup(root, &name("docs")).await.unwrap();

    assert_eq!(
        err(fs.mkdir(root, &name("docs")).await),
        code(nfsstat3::NFS3ERR_EXIST)
    );
    assert_eq!(
        err(fs.create_exclusive(root, &name("hello.txt")).await),
        code(nfsstat3::NFS3ERR_EXIST)
    );
    assert_eq!(
        err(fs.create(root, &name(".."), sattr3::default()).await),
        code(nfsstat3::NFS3ERR_INVAL)
    );
    assert_eq!(
        err(fs.mkdir(root, &name(&"x".repeat(300))).await),
        code(nfsstat3::NFS3ERR_NAMETOOLONG)
    );
    assert_eq!(
        err(fs.write(docs, 0, b"x").await),
        code(nfsstat3::NFS3ERR_ISDIR)
    );
    assert_eq!(
        err(fs.rename(root, &name("docs"), docs, &name("inside")).await),
        code(nfsstat3::NFS3ERR_INVAL)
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
        code(nfsstat3::NFS3ERR_NOTSUPP)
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
async fn a_listing_leaves_out_the_appledouble_file_of_a_file_or_folder_next_to_it() {
    // macOS keeps a file's extended attributes (Finder tags, `com.apple.provenance`) in a
    // `._<name>` file next to it on NFS. On a local disk they are invisible, so a listing
    // leaves them out while the file they belong to is there. An orphan stays listed: the
    // kernel has to see it to clean it up before it removes the folder.
    let (_, fs) = drive();
    let root = fs.root_dir();
    let docs = fs.lookup(root, &name("docs")).await.unwrap();
    for made in [
        "._hello.txt",
        "._docs",
        ".DS_Store",
        "._.DS_Store",
        "._gone",
    ] {
        fs.create(root, &name(made), sattr3::default())
            .await
            .expect("create");
    }
    let (tags, _) = fs
        .create(docs, &name("._notes.txt"), sattr3::default())
        .await
        .unwrap();
    fs.write(tags, 0, b"tags").await.unwrap();

    let listed = |dir| {
        let fs = &fs;
        async move {
            let mut names: Vec<String> = fs
                .readdir(dir, 0, 100)
                .await
                .expect("readdir")
                .entries
                .into_iter()
                .map(|e| String::from_utf8(e.name.0).unwrap())
                .collect();
            names.sort();
            names
        }
    };
    let root_names = listed(root).await;
    assert!(root_names.contains(&".DS_Store".to_string()));
    assert!(root_names.contains(&"._gone".to_string()), "{root_names:?}");
    for hidden in ["._hello.txt", "._docs", "._.DS_Store"] {
        assert!(!root_names.contains(&hidden.to_string()), "{root_names:?}");
    }
    assert_eq!(listed(docs).await, ["notes.txt"]);

    // The kernel still finds them by name.
    assert_eq!(fs.lookup(docs, &name("._notes.txt")).await.ok(), Some(tags));
    assert_eq!(
        fs.read(tags, 0, 100).await.unwrap(),
        (b"tags".to_vec(), true)
    );
}

#[tokio::test]
async fn listing_pages_skip_hidden_appledouble_files_without_losing_entries() {
    let (_, fs) = drive();
    let root = fs.root_dir();
    for i in 0..5 {
        fs.create(root, &name(&format!("._file-{i}.txt")), sattr3::default())
            .await
            .unwrap();
    }

    let mut seen = Vec::new();
    let mut after = 0;
    loop {
        let page = fs.readdir(root, after, 2).await.expect("page");
        seen.extend(page.entries.iter().map(|e| e.fileid));
        if page.end {
            break;
        }
        after = *seen.last().unwrap();
    }
    // docs, hello.txt and file-0 to file-4.
    assert_eq!(seen.len(), 7, "{seen:?}");
}

#[tokio::test]
async fn a_read_only_drive_reads_as_before_and_refuses_every_change_as_a_read_only_file_system() {
    // SPEC §5.6: another Mac holds the Writer Lease, or took it over from this one.
    let (_, view, fs) = drive_and_view();
    let root = fs.root_dir();
    let hello = fs.lookup(root, &name("hello.txt")).await.unwrap();
    let docs = fs.lookup(root, &name("docs")).await.unwrap();

    view.set_read_only();

    assert!(matches!(fs.capabilities(), VFSCapabilities::ReadOnly));
    assert_eq!(
        fs.read(hello, 0, 100).await.unwrap(),
        (HELLO.to_vec(), true)
    );
    let rofs = code(nfsstat3::NFS3ERR_ROFS);
    let truncate = sattr3 {
        size: set_size3::size(0),
        ..sattr3::default()
    };
    assert_eq!(err(fs.write(hello, 0, b"x").await), rofs);
    assert_eq!(err(fs.setattr(hello, truncate).await), rofs);
    assert_eq!(
        err(fs.create(root, &name("new.txt"), sattr3::default()).await),
        rofs
    );
    assert_eq!(err(fs.create_exclusive(root, &name("new.txt")).await), rofs);
    assert_eq!(err(fs.mkdir(root, &name("dir")).await), rofs);
    assert_eq!(err(fs.remove(root, &name("hello.txt")).await), rofs);
    assert_eq!(
        err(fs
            .rename(root, &name("hello.txt"), docs, &name("moved.txt"))
            .await),
        rofs
    );
    assert_eq!(
        fs.read(hello, 0, 100).await.unwrap(),
        (HELLO.to_vec(), true)
    );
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

/// The Drive's Head as its Durable Object keeps it: moved only by compare-and-swap.
#[derive(Default)]
struct Heads(std::sync::Mutex<Option<Head>>);

impl HeadStore for Heads {
    fn move_head(
        &self,
        _drive_id: &[u8; 32],
        expected: Option<Head>,
        head: Head,
    ) -> slashfs_core::Result<()> {
        let mut current = self.0.lock().unwrap();
        if *current != expected {
            return Err(slashfs_core::Error::HeadMoved { current: *current });
        }
        *current = Some(head);
        Ok(())
    }
}

#[tokio::test]
async fn a_full_buffer_holds_the_write_reply_back_and_then_answers_it_normally() {
    // SPEC §5.5.2: a full Pending buffer delays the WRITE reply. It never answers
    // JUKEBOX or NOSPC, so the caller just sees `write()` take longer.
    let store = Arc::new(Store::default());
    let config = ReaderConfig {
        pending_cap: 256 * 1024,
        pending_floor: 64 * 1024,
        ..ReaderConfig::default()
    };
    let view = Arc::new(DriveView::new(
        Arc::clone(&store),
        &Drive::generate(),
        None,
        config,
    ));
    let fs = Arc::new(DriveFs::new(Arc::clone(&view)));
    let (id, _) = fs
        .create(fs.root_dir(), &name("big.bin"), sattr3::default())
        .await
        .unwrap();
    let piece = vec![7_u8; 128 * 1024];
    fs.write(id, 0, &piece).await.expect("fits");
    fs.write(id, 128 * 1024, &piece)
        .await
        .expect("fits, now full");

    let mut third = tokio::spawn({
        let fs = Arc::clone(&fs);
        let piece = piece.clone();
        async move { fs.write(id, 256 * 1024, &piece).await }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut third)
            .await
            .is_err(),
        "the reply is held back: neither an error nor a result yet"
    );

    // The uploader starts, a Commit lands, and the held reply is released.
    let committer = Committer::start(
        Arc::clone(&view),
        Arc::new(Heads::default()),
        CommitConfig {
            idle: Duration::from_millis(50),
            ..CommitConfig::default()
        },
    )
    .unwrap();
    let attr = tokio::time::timeout(Duration::from_secs(10), third)
        .await
        .expect("released once there is room")
        .unwrap()
        .expect("an ordinary reply, not JUKEBOX or NOSPC");
    assert_eq!(attr.size, 384 * 1024);
    committer.stop();
}
