use slashfs_core::manifest::{FileNode, FolderNode, Location};
use slashfs_core::storage::{Storage, TxSeq, fake::FakeStorage};
use slashfs_core::{Drive, Error, Head, SourceDir, cat, read, seed};

fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed | 1;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push((state & 0xff) as u8);
    }
    out
}

fn mixed_dir() -> (SourceDir, Vec<(String, Vec<u8>)>) {
    let tiny = bytes(1, 10);
    let small = bytes(2, 4_000);
    let big = bytes(3, 9 * 1024 * 1024);
    let nested = bytes(4, 2 * 1024 * 1024);
    let empty: Vec<u8> = Vec::new();

    let mut sub = SourceDir::new();
    sub.insert_file("nested.bin", nested.clone());

    let mut root = SourceDir::new();
    root.insert_file("tiny.txt", tiny.clone());
    root.insert_file("small.bin", small.clone());
    root.insert_file("big.bin", big.clone());
    root.insert_file("empty.dat", empty.clone());
    root.insert_dir("sub", sub);

    let expected = vec![
        ("tiny.txt".to_string(), tiny),
        ("small.bin".to_string(), small),
        ("big.bin".to_string(), big),
        ("empty.dat".to_string(), empty),
        ("sub/nested.bin".to_string(), nested),
    ];
    (root, expected)
}

#[test]
fn seed_then_read_every_file_is_byte_identical() {
    let store = FakeStorage::new();
    let (dir, expected) = mixed_dir();

    let drive = Drive::generate();

    let head = seed(&store, &drive, &dir, None).expect("seed");

    for (path, want) in &expected {
        let got = cat(&store, &drive, head, path).expect("cat");
        assert_eq!(&got, want, "file {path} round-tripped wrong");
    }
}

#[test]
fn re_seeding_the_same_folder_uploads_no_new_chunks() {
    let store = FakeStorage::new();
    let (dir, _) = mixed_dir();

    let drive = Drive::generate();

    let head1 = seed(&store, &drive, &dir, None).expect("first seed");
    let packs_after_first = store.pack_count();

    let head2 = seed(&store, &drive, &dir, Some(head1)).expect("second seed");
    let packs_after_second = store.pack_count();

    assert_eq!(
        packs_after_second - packs_after_first,
        1,
        "re-seed should add only the new Manifest Pack, not re-upload Chunks"
    );

    let (_, expected) = mixed_dir();
    for (path, want) in &expected {
        assert_eq!(&cat(&store, &drive, head2, path).expect("cat"), want);
    }
}

#[test]
fn reusing_chunks_points_the_new_manifest_at_the_old_pack() {
    let store = FakeStorage::new();
    let mut dir = SourceDir::new();
    dir.insert_file("a.bin", bytes(7, 5 * 1024 * 1024));

    let drive = Drive::generate();

    let head1 = seed(&store, &drive, &dir, None).expect("first seed");
    let first_tx = first_chunk_location(&store, &drive, head1, "a.bin").tx_seq;

    let head2 = seed(&store, &drive, &dir, Some(head1)).expect("second seed");
    let second_tx = first_chunk_location(&store, &drive, head2, "a.bin").tx_seq;

    assert_eq!(
        first_tx, second_tx,
        "a reused Chunk must still point at the Pack it was first uploaded in"
    );
}

#[test]
fn reading_a_range_in_a_large_file_fetches_only_covering_chunks() {
    let store = FakeStorage::new();
    let big = bytes(5, 12 * 1024 * 1024);
    let mut dir = SourceDir::new();
    dir.insert_file("big.bin", big.clone());

    let drive = Drive::generate();

    let head = seed(&store, &drive, &dir, None).expect("seed");

    let offset = (6 * 1024 * 1024) as u64;
    let length = 4096u64;

    store.reset_fetch_log();
    let got = read(&store, &drive, head, "big.bin", offset, length).expect("ranged read");
    assert_eq!(got, &big[offset as usize..(offset + length) as usize]);

    let (file, _) = file_node(&store, &drive, head, "big.bin");
    let covering = file.chunks_for_range(offset, length).expect("hits").len();
    let fetched = store.fetched_segments().len();
    assert!(
        covering <= 2,
        "a 4 KiB read should cover at most two Chunks, covered {covering}"
    );
    assert!(
        fetched <= 2 * 16,
        "a small ranged read fetched too many segments: {fetched}"
    );
    assert!(fetched >= 1, "a read must fetch at least one segment");
}

#[test]
fn a_tampered_chunk_fails_to_decrypt_with_a_clear_error() {
    struct Corrupting {
        inner: FakeStorage,
    }
    impl Storage for Corrupting {
        fn commit(
            &self,
            drive_id: &[u8; 32],
            packs: &[slashfs_core::pack::Pack],
        ) -> slashfs_core::Result<Vec<TxSeq>> {
            self.inner.commit(drive_id, packs)
        }
        fn read_range(
            &self,
            tx_seq: TxSeq,
            offset: u64,
            length: u64,
        ) -> slashfs_core::Result<Vec<u8>> {
            let mut data = self.inner.read_range(tx_seq, offset, length)?;
            if let Some(b) = data.last_mut() {
                *b ^= 0x01;
            }
            Ok(data)
        }
    }

    let store = Corrupting {
        inner: FakeStorage::new(),
    };
    let mut dir = SourceDir::new();
    dir.insert_file("secret.bin", bytes(9, 2 * 1024 * 1024));

    let drive = Drive::generate();
    let head = seed(&store, &drive, &dir, None).expect("seed");
    let err = cat(&store, &drive, head, "secret.bin").expect_err("corrupted read must fail");
    assert!(matches!(err, Error::Decrypt), "got {err:?}");
}

#[test]
fn reading_a_missing_path_is_a_clear_error() {
    let store = FakeStorage::new();
    let (dir, _) = mixed_dir();
    let drive = Drive::generate();
    let head = seed(&store, &drive, &dir, None).expect("seed");

    assert!(matches!(
        cat(&store, &drive, head, "nope.txt"),
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        cat(&store, &drive, head, "sub"),
        Err(Error::WrongKind { .. })
    ));
}

#[test]
fn a_commit_larger_than_the_pack_cap_spans_several_packs() {
    let store = FakeStorage::new();
    let mut dir = SourceDir::new();
    dir.insert_file("huge.bin", bytes(11, 150 * 1024 * 1024));

    let drive = Drive::generate();

    let head = seed(&store, &drive, &dir, None).expect("seed");
    assert!(
        store.pack_count() >= 3,
        "150 MiB should need at least three 64 MiB Packs, got {}",
        store.pack_count()
    );

    let got = cat(&store, &drive, head, "huge.bin").expect("cat");
    assert_eq!(got, bytes(11, 150 * 1024 * 1024));
}

fn file_node(store: &impl Storage, drive: &Drive, head: Head, path: &str) -> (FileNode, TxSeq) {
    let cipher = drive.keys.cipher();
    let fetch = |at: Location| {
        let sealed = store
            .read_range(at.tx_seq, at.offset, at.length)
            .expect("read node");
        cipher.open_manifest(&sealed).expect("open")
    };
    let root = FolderNode::decode(&fetch(head.root)).expect("decode");
    let entry = root.child(path).expect("entry in root");
    let at = entry.node.resolve(head.root.tx_seq).expect("resolve");
    (FileNode::decode(&fetch(at)).expect("decode"), at.tx_seq)
}

fn first_chunk_location(store: &impl Storage, drive: &Drive, head: Head, path: &str) -> Location {
    let (file, holder) = file_node(store, drive, head, path);
    file.chunks
        .first()
        .expect("a chunk")
        .location
        .resolve(holder)
        .expect("resolve")
}
