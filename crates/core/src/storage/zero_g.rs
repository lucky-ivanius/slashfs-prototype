//! The persistent 0G Storage backend (SPEC §4.1, §5.4, §5.5).
//!
//! [`ZeroGStorage`] commits Packs to a real 0G network and reads byte ranges back through
//! storage-node segment RPC, so a Drive seeded in one process can be read in another.
//!
//! - **Commit** (SPEC §5.5 step 4): each Pack's 0G Merkle tree is computed here, and the
//!   [Coordinator](crate::coordinator) gets each Pack's `length` and submission `nodes`. It sends
//!   all of the Commit's Packs in one Flow `batchSubmit` (ADR-0004), tagged with the Drive
//!   ID, pays for it, and returns each Pack's sequence number. This client then uploads
//!   the segments with their proofs to storage nodes, which is unsigned RPC, and returns
//!   once every Pack is finalized. It holds no wallet and never talks to an EVM node.
//! - **Read:** a range is split into per-segment calls (see
//!   [`plan_segments`](super::plan_segments)), each asking only for the 256-byte sectors
//!   that cover it with `zgs_downloadSegmentByTxSeq`. The calls run in parallel and each
//!   goes to a node whose shard holds that segment (SPEC §5.4). The indexer gateway is not
//!   used.
//!
//! The Merkle tree, segment proofs, shard configs and the storage-node and indexer RPC
//! all come from `slashfs-zg`, slashfs's own 0G client (ADR-0007). This module only turns
//! Packs into `slashfs-zg` calls.
//!
//! `slashfs-zg` is async; this type owns a Tokio runtime and blocks on it, so the
//! [`Storage`] trait stays synchronous. Do not call it from inside another Tokio runtime.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};
use futures::future::try_join_all;
use futures::{StreamExt, TryStreamExt};
use slashfs_zg::{
    FileInfo, IndexerClient, MerkleTree, SegmentWithProof, ShardedNode, StorageNodeClient,
    check_replica, data_segments, segment_range,
};

use crate::coordinator::{CoordinatorClient, PackSubmission};
use crate::error::{Error, Result};
use crate::pack::Pack;

use super::{SECTOR_SIZE, SECTORS_PER_SEGMENT, SegmentRequest, Storage, TxSeq, plan_segments};

/// Segments per storage-node upload call (the 0G SDK's default).
const UPLOAD_TASK_SIZE: usize = 10;

/// Packs of one Commit that upload at the same time (the 0G SDK's default batch).
const PACKS_IN_FLIGHT: usize = 10;

/// Upload calls of one Pack in flight at a time. With [`PACKS_IN_FLIGHT`] Packs, at most
/// 10 × 4 × 10 segments (100 MiB of segment data) are held for upload at once.
const UPLOADS_IN_FLIGHT: usize = 4;

/// How often to ask storage nodes whether a Pack has appeared or been finalized. The SDKs
/// poll at 1 s (SPEC §7).
const LOG_POLL: Duration = Duration::from_secs(1);

/// How long storage nodes may take to see a landed transaction's log entry.
const LOG_ENTRY_TIMEOUT: Duration = Duration::from_secs(180);

/// How long storage nodes may take to finalize a Pack once its segments are uploaded.
const FINALIZE_TIMEOUT: Duration = Duration::from_secs(300);

/// The longest one [`read_range`](Storage::read_range) may take. A mount gives up on a
/// read after 4 s (SPEC §5.4), but the fetch behind it holds a reader thread, and while
/// it runs every later request for the same item joins it. Without this bound a dropped
/// connection keeps a Chunk failing until the HTTP client's own timeout, well after the
/// network is back.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// How calls that may wait are retried: node discovery and every call of a Commit after
/// the Coordinator has paid. These are the 0G SDK's defaults (5 attempts, 5 s apart), so a
/// brief outage does not waste a paid-for Commit. Reads are not retried; they try the
/// next node instead, within [`READ_TIMEOUT`].
const RPC_RETRY: Retry = Retry {
    attempts: 5,
    interval: Duration::from_secs(5),
};

/// Where a 0G network's services live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroGConfig {
    /// The storage indexer, used only to discover storage nodes (SPEC §5.4).
    pub indexer: String,
}

impl ZeroGConfig {
    /// The 0G-Galileo testnet, for development (SPEC §2).
    #[must_use]
    pub fn galileo() -> Self {
        Self {
            indexer: "https://indexer-storage-testnet-turbo.0g.ai".to_string(),
        }
    }

    /// 0G mainnet, for the alpha (SPEC §2).
    #[must_use]
    pub fn mainnet() -> Self {
        Self {
            indexer: "https://indexer-storage-turbo.0g.ai".to_string(),
        }
    }
}

/// A [`Storage`] backed by a real 0G network.
pub struct ZeroGStorage {
    runtime: tokio::runtime::Runtime,
    /// Pays for Commits. `None` for a read-only backend.
    coordinator: Option<CoordinatorClient>,
    indexer: IndexerClient,
    /// The indexer's trusted storage nodes, the fallback for every read.
    trusted: Vec<StorageNodeClient>,
    /// Read routes keyed by Pack sequence number, filled on first read (or by `commit`).
    routes: Mutex<HashMap<u64, Arc<PackRoute>>>,
}

/// How to read one Pack: where it sits in the Flow and which nodes to ask.
struct PackRoute {
    /// The Pack's first segment in the global Flow, which decides each segment's shard.
    start_segment: u64,
    /// The Pack's size in bytes.
    size: u64,
    /// Nodes to try, most likely holders first.
    nodes: Vec<StorageNodeClient>,
}

/// A Pack ready to Commit: its bytes, its 0G Merkle tree, and what the Coordinator needs to
/// submit it.
struct PreparedPack<'a> {
    bytes: &'a [u8],
    tree: MerkleTree,
    submission: PackSubmission,
}

impl<'a> PreparedPack<'a> {
    /// Computes a Pack's 0G Merkle tree and submission `nodes`. Only the client can,
    /// because the Coordinator never sees Pack bytes (SPEC §4.2). The Coordinator sets the tags
    /// and the submitter.
    fn new(bytes: &'a [u8]) -> anyhow::Result<Self> {
        let tree = MerkleTree::new(bytes).context("computing a Pack's Merkle tree")?;
        let submission = PackSubmission {
            length: bytes.len() as u64,
            nodes: tree.submission_nodes().iter().map(Into::into).collect(),
        };
        Ok(Self {
            bytes,
            tree,
            submission,
        })
    }
}

impl ZeroGStorage {
    /// Connects to the 0G network in `config` and discovers its storage nodes.
    ///
    /// `coordinator` pays for Commits on behalf of the signed-in user. Pass `None` for a
    /// read-only backend; [`commit`](Storage::commit) then fails.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] if the runtime cannot start, the indexer cannot be
    /// reached, or it lists no usable storage nodes.
    pub fn connect(config: ZeroGConfig, coordinator: Option<CoordinatorClient>) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::Storage(format!("starting the 0G runtime: {e}")))?;
        let (indexer, trusted) = runtime
            .block_on(discover(&config.indexer))
            .map_err(storage_error)?;
        Ok(Self {
            runtime,
            coordinator,
            indexer,
            trusted,
            routes: Mutex::new(HashMap::new()),
        })
    }

    async fn commit_async(
        &self,
        drive_id: &[u8; 32],
        packs: &[Pack],
    ) -> anyhow::Result<Vec<TxSeq>> {
        let coordinator = self
            .coordinator
            .as_ref()
            .context("committing to 0G needs a Coordinator sign-in")?;
        ensure!(!packs.is_empty(), "a Commit needs at least one Pack");

        let prepared = packs
            .iter()
            .map(|p| PreparedPack::new(p.bytes()))
            .collect::<anyhow::Result<Vec<_>>>()?;
        // One node per shard, so every segment has somewhere to go. They are picked before
        // the Coordinator pays, as the 0G SDK does, so an unreachable indexer costs nothing.
        let clients = with_retries(RPC_RETRY, || self.indexer.select_nodes(1, &[]))
            .await
            .context("selecting storage nodes for upload")?;
        let shards: Vec<_> = clients
            .iter()
            .map(StorageNodeClient::shard_config)
            .collect();
        ensure!(
            !clients.is_empty() && check_replica(&shards, 1),
            "the 0G indexer offered no set of storage nodes that covers every shard"
        );
        // The nodes we upload to hold each Pack before the indexer knows about it.
        let nodes = merge_nodes(&clients, &self.trusted);

        let submissions: Vec<PackSubmission> =
            prepared.iter().map(|p| p.submission.clone()).collect();
        let landed = coordinator.submit_commit(drive_id, &submissions).await?;
        ensure!(
            landed.tx_seqs.len() == packs.len(),
            "the Coordinator returned {} sequence numbers for {} Packs",
            landed.tx_seqs.len(),
            packs.len()
        );
        let tx_hash = landed.tx_hash.as_str();

        let mut uploads = futures::stream::iter(prepared.iter().zip(&landed.tx_seqs))
            .map(|(pack, &seq)| {
                let clients = &clients;
                async move {
                    let infos = wait_for_log_entry(clients, seq, pack, tx_hash).await?;
                    upload_segments(clients, &infos, pack).await?;
                    wait_until_finalized(clients, seq).await?;
                    let tx = &infos[0].tx;
                    Ok::<_, anyhow::Error>((seq, tx.start_entry_index, tx.size))
                }
            })
            .buffer_unordered(PACKS_IN_FLIGHT);
        while let Some(done) = uploads.next().await {
            let (seq, start_entry_index, size) = done?;
            self.remember(seq, PackRoute::new(start_entry_index, size, nodes.clone()));
        }
        drop(uploads);
        Ok(landed.tx_seqs)
    }

    async fn read_range_async(
        &self,
        tx_seq: TxSeq,
        offset: u64,
        length: u64,
    ) -> anyhow::Result<Vec<u8>> {
        let route = self.route(tx_seq).await?;
        let end = offset.checked_add(length).context("read range overflows")?;
        ensure!(
            end <= route.size,
            "range [{offset}, {end}) is past the {}-byte Pack {}",
            route.size,
            tx_seq.0
        );
        let pieces = try_join_all(
            plan_segments(offset, length)
                .into_iter()
                .map(|req| fetch_piece(&route, tx_seq, req)),
        )
        .await?;
        Ok(pieces.concat())
    }

    /// Returns the read route for a Pack, looking it up on first use.
    async fn route(&self, tx_seq: TxSeq) -> anyhow::Result<Arc<PackRoute>> {
        if let Some(found) = self.lock_routes().get(&tx_seq.0) {
            return Ok(Arc::clone(found));
        }

        let mut info = None;
        let mut last_error = None;
        for node in &self.trusted {
            match node.get_file_info_by_tx_seq(tx_seq.0).await {
                Ok(Some(found)) => {
                    info = Some(found);
                    break;
                }
                Ok(None) => {}
                Err(e) => last_error = Some(e),
            }
        }
        let info = match (info, last_error) {
            (Some(info), _) => info,
            (None, Some(e)) => {
                return Err(
                    anyhow::Error::new(e).context(format!("looking up Pack {} on 0G", tx_seq.0))
                );
            }
            (None, None) => bail!("Pack {} is not on 0G", tx_seq.0),
        };

        // Ask the indexer which nodes hold this Pack (SPEC §5.4), once per Pack. If it
        // does not know yet, every trusted node is still tried.
        let located = match self
            .indexer
            .get_file_locations(&info.tx.data_merkle_root)
            .await
        {
            Ok(Some(found)) => clients_for(&self.indexer, &found),
            _ => Vec::new(),
        };
        let nodes = merge_nodes(&located, &self.trusted);
        Ok(self.remember(
            tx_seq,
            PackRoute::new(info.tx.start_entry_index, info.tx.size, nodes),
        ))
    }

    fn remember(&self, tx_seq: TxSeq, route: PackRoute) -> Arc<PackRoute> {
        let route = Arc::new(route);
        self.lock_routes().insert(tx_seq.0, Arc::clone(&route));
        route
    }

    fn lock_routes(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<PackRoute>>> {
        // The map is only a cache, so a panic elsewhere cannot leave it inconsistent.
        self.routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Storage for ZeroGStorage {
    fn commit(&self, drive_id: &[u8; 32], packs: &[Pack]) -> Result<Vec<TxSeq>> {
        self.runtime
            .block_on(self.commit_async(drive_id, packs))
            .map_err(storage_error)
    }

    fn read_range(&self, tx_seq: TxSeq, offset: u64, length: u64) -> Result<Vec<u8>> {
        self.runtime
            .block_on(async {
                tokio::time::timeout(READ_TIMEOUT, self.read_range_async(tx_seq, offset, length))
                    .await
                    .unwrap_or_else(|_| {
                        Err(anyhow!(
                            "reading Pack {} took longer than {READ_TIMEOUT:?}",
                            tx_seq.0
                        ))
                    })
            })
            .map_err(storage_error)
    }
}

/// Connects to the indexer and builds clients for its trusted storage nodes.
async fn discover(indexer_url: &str) -> anyhow::Result<(IndexerClient, Vec<StorageNodeClient>)> {
    let indexer = IndexerClient::new(indexer_url)
        .with_context(|| format!("connecting to the 0G indexer at {indexer_url}"))?;
    let nodes = with_retries(RPC_RETRY, || indexer.get_shard_nodes())
        .await
        .with_context(|| format!("listing storage nodes from the 0G indexer at {indexer_url}"))?;
    let trusted = clients_for(&indexer, &nodes.trusted);
    ensure!(
        !trusted.is_empty(),
        "the 0G indexer at {indexer_url} lists no usable storage nodes"
    );
    Ok((indexer, trusted))
}

/// Waits until every upload node has the log entry for Pack `seq`, and checks that it names
/// the Pack we built. Returns each node's view of it, in `clients` order.
async fn wait_for_log_entry(
    clients: &[StorageNodeClient],
    seq: TxSeq,
    pack: &PreparedPack<'_>,
    tx_hash: &str,
) -> anyhow::Result<Vec<FileInfo>> {
    let root = pack.tree.root();
    let deadline = Instant::now() + LOG_ENTRY_TIMEOUT;
    loop {
        let infos = file_infos(clients, seq).await?;
        if infos.iter().all(Option::is_some) {
            let infos: Vec<FileInfo> = infos.into_iter().flatten().collect();
            for info in &infos {
                ensure!(
                    info.tx.data_merkle_root == root,
                    "Pack {} has Merkle root 0x{}, expected 0x{}",
                    seq.0,
                    hex::encode(info.tx.data_merkle_root),
                    hex::encode(root)
                );
                ensure!(
                    info.tx.size == pack.submission.length,
                    "Pack {} has the wrong size",
                    seq.0
                );
            }
            return Ok(infos);
        }
        ensure!(
            Instant::now() < deadline,
            "storage nodes did not see Pack {} of transaction {tx_hash} within {LOG_ENTRY_TIMEOUT:?}",
            seq.0
        );
        tokio::time::sleep(LOG_POLL).await;
    }
}

/// Waits until every upload node has finalized Pack `seq`.
async fn wait_until_finalized(clients: &[StorageNodeClient], seq: TxSeq) -> anyhow::Result<()> {
    let deadline = Instant::now() + FINALIZE_TIMEOUT;
    loop {
        let infos = file_infos(clients, seq).await?;
        if infos
            .iter()
            .all(|i| i.as_ref().is_some_and(|i| i.finalized))
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "storage nodes did not finalize Pack {} within {FINALIZE_TIMEOUT:?}",
            seq.0
        );
        tokio::time::sleep(LOG_POLL).await;
    }
}

async fn file_infos(
    clients: &[StorageNodeClient],
    seq: TxSeq,
) -> anyhow::Result<Vec<Option<FileInfo>>> {
    try_join_all(clients.iter().map(|c| async move {
        with_retries(RPC_RETRY, || c.get_file_info_by_tx_seq(seq.0))
            .await
            .with_context(|| format!("asking {} about Pack {}", c.url(), seq.0))
    }))
    .await
}

/// Uploads a Pack's segments, with their proofs, to the nodes whose shards hold them. This
/// is plain storage-node RPC and needs no wallet (SPEC §7). `infos` is each node's
/// [`FileInfo`] for the Pack, in `clients` order.
///
/// It follows the 0G SDK's segment uploader: each node gets the segments of its shard, up
/// to [`UPLOAD_TASK_SIZE`] per call, and nodes that already finalized the Pack get none.
async fn upload_segments(
    clients: &[StorageNodeClient],
    infos: &[FileInfo],
    pack: &PreparedPack<'_>,
) -> anyhow::Result<()> {
    upload_segments_with(clients, infos, pack, RPC_RETRY).await
}

/// [`upload_segments`] with its retry policy given, so tests need not wait.
async fn upload_segments_with(
    clients: &[StorageNodeClient],
    infos: &[FileInfo],
    pack: &PreparedPack<'_>,
    retry: Retry,
) -> anyhow::Result<()> {
    let mut tasks = Vec::new();
    for (client, info) in clients.iter().zip(infos) {
        if info.finalized {
            continue;
        }
        let shard = client.shard_config();
        let step =
            usize::try_from(shard.num_shard).context("a storage node has too many shards")?;
        // Segment numbers are global for sharding, and Pack-relative in the upload.
        let global = segment_range(info.tx.start_entry_index, info.tx.size);
        let mut segment = shard.next_segment_index(global.start);
        while segment < global.end {
            let first = usize::try_from(segment - global.start)
                .context("a Pack segment index does not fit in memory")?;
            tasks.push((client, first, step));
            segment =
                segment.saturating_add(shard.num_shard.saturating_mul(UPLOAD_TASK_SIZE as u64));
        }
    }
    // Each call holds its segments' bytes and their JSON encoding until it returns, so
    // only a few run at once.
    futures::stream::iter(tasks)
        .map(|(client, first, step)| async move {
            let segments = segment_batch(pack, first, step)?;
            if segments.is_empty() {
                return Ok(());
            }
            match with_retries(retry, || client.upload_segments(&segments)).await {
                // A node that already has a segment turns the upload down; that is success.
                Err(e) if !e.is_duplicate_upload() => Err(anyhow::Error::new(e)
                    .context(format!("uploading segments of a Pack to {}", client.url()))),
                _ => Ok(()),
            }
        })
        .buffer_unordered(UPLOADS_IN_FLIGHT)
        .try_collect::<()>()
        .await
}

/// Up to [`UPLOAD_TASK_SIZE`] segments of a Pack with their proofs: segment `first`, then
/// every `step`th one after it, stopping at the Pack's last data segment.
fn segment_batch(
    pack: &PreparedPack<'_>,
    first: usize,
    step: usize,
) -> anyhow::Result<Vec<SegmentWithProof>> {
    let segments = data_segments(pack.bytes.len());
    (first..segments)
        .step_by(step)
        .take(UPLOAD_TASK_SIZE)
        .map(|index| {
            SegmentWithProof::new(pack.bytes, &pack.tree, index)
                .with_context(|| format!("cutting segment {index} of a Pack"))
        })
        .collect()
}

/// Fetches one segment-bounded piece of a range from whichever node serves it.
async fn fetch_piece(
    route: &PackRoute,
    tx_seq: TxSeq,
    req: SegmentRequest,
) -> anyhow::Result<Vec<u8>> {
    let (start_entry, end_entry) = entry_range(req);
    let want = ((end_entry - start_entry) * SECTOR_SIZE) as usize;
    // `start_segment` comes from a storage node, so a bad one must not overflow.
    let global_segment = route
        .start_segment
        .checked_add(req.segment)
        .context("a storage node placed the Pack past the end of the Flow")?;

    let mut last_error = None;
    for node in &route.nodes {
        if !node.shard_config().has_segment(global_segment) {
            continue;
        }
        match node
            .download_segment_by_tx_seq(tx_seq.0, start_entry, end_entry)
            .await
        {
            Ok(Some(sectors)) if sectors.len() == want => {
                let skip = (req.skip % SECTOR_SIZE) as usize;
                return Ok(sectors[skip..skip + req.take as usize].to_vec());
            }
            // A node that does not hold the segment answers null; try the next one.
            Ok(_) => {}
            Err(e) => last_error = Some(e),
        }
    }
    match last_error {
        Some(e) => Err(anyhow::Error::new(e).context(format!(
            "no storage node served segment {} of Pack {}",
            req.segment, tx_seq.0
        ))),
        None => bail!(
            "no storage node holds segment {} of Pack {}",
            req.segment,
            tx_seq.0
        ),
    }
}

/// The Pack-relative 256-byte entries `[start, end)` that cover a segment request.
fn entry_range(req: SegmentRequest) -> (u64, u64) {
    let base = req.segment * SECTORS_PER_SEGMENT;
    let start = base + req.skip / SECTOR_SIZE;
    let end = base + (req.skip + req.take).div_ceil(SECTOR_SIZE);
    (start, end)
}

impl PackRoute {
    fn new(start_entry_index: u64, size: u64, nodes: Vec<StorageNodeClient>) -> Self {
        Self {
            start_segment: start_entry_index / SECTORS_PER_SEGMENT,
            size,
            nodes,
        }
    }
}

/// Builds clients from indexer node records, sharing the indexer's connection pool and
/// skipping any record with a bad URL or shard config.
fn clients_for(indexer: &IndexerClient, nodes: &[ShardedNode]) -> Vec<StorageNodeClient> {
    nodes
        .iter()
        .filter_map(|n| indexer.storage_node(n).ok())
        .collect()
}

/// `first` then `rest`, without repeating a node. Nodes are the same when their URLs, as
/// the indexer lists them, are.
fn merge_nodes(first: &[StorageNodeClient], rest: &[StorageNodeClient]) -> Vec<StorageNodeClient> {
    let mut out: Vec<StorageNodeClient> = Vec::with_capacity(first.len() + rest.len());
    for node in first.iter().chain(rest) {
        if !out.iter().any(|n| n.url() == node.url()) {
            out.push(node.clone());
        }
    }
    out
}

/// How often to try a call, and how long to wait between tries.
#[derive(Debug, Clone, Copy)]
struct Retry {
    attempts: u32,
    interval: Duration,
}

/// Runs `call` until it succeeds, fails for a reason another try cannot fix, or has been
/// tried `retry.attempts` times. `slashfs-zg` never retries on its own.
///
/// Only transport failures are retried: no answer, or an HTTP error status from something
/// in front of the node. A JSON-RPC error is the node's considered answer, such as a
/// rejected proof or a duplicate upload, so it is returned at once.
async fn with_retries<T, F, Fut>(retry: Retry, mut call: F) -> slashfs_zg::Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = slashfs_zg::Result<T>>,
{
    let mut attempt = 1;
    loop {
        match call().await {
            Err(e) if attempt < retry.attempts && is_transient(&e) => {
                attempt += 1;
                tokio::time::sleep(retry.interval).await;
            }
            done => return done,
        }
    }
}

fn is_transient(err: &slashfs_zg::Error) -> bool {
    matches!(
        err,
        slashfs_zg::Error::Http { .. } | slashfs_zg::Error::HttpStatus { .. }
    )
}

/// Turns a backend error into the engine's, keeping the whole cause chain as text.
///
/// `slashfs-zg` and the Coordinator client return their own error types; this module wraps
/// them in `anyhow` to add context, and the public API still only exposes [`Error`].
fn storage_error(err: anyhow::Error) -> Error {
    Error::Storage(format!("{err:#}"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use slashfs_zg::{ShardConfig, Transaction};

    use super::*;
    use crate::storage::SEGMENT_SIZE;

    fn heights(pack_bytes: usize) -> Vec<u32> {
        let bytes: Vec<u8> = (0..pack_bytes).map(|i| (i * 7 + 3) as u8).collect();
        let prepared = PreparedPack::new(&bytes).unwrap();
        assert_eq!(prepared.submission.length, pack_bytes as u64);
        prepared.submission.nodes.iter().map(|n| n.height).collect()
    }

    // 0G pads a file to a multiple of nextPow2(sectors)/16 sectors (at least 1), then
    // splits it into subtrees of falling power-of-two size (SPEC §7).

    #[test]
    fn a_pack_of_one_byte_is_one_single_sector_node() {
        assert_eq!(heights(1), vec![0]);
    }

    #[test]
    fn a_pack_of_three_sectors_is_a_two_sector_and_a_one_sector_node() {
        assert_eq!(heights(3 * 256), vec![1, 0]);
    }

    #[test]
    fn a_pack_of_seventeen_sectors_pads_to_eighteen() {
        // nextPow2(17) = 32, so it pads to a multiple of 2 sectors: 16 + 2.
        assert_eq!(heights(17 * 256), vec![4, 1]);
    }

    #[test]
    fn a_pack_just_over_one_segment_pads_to_an_eighth_more() {
        // 1025 sectors: nextPow2 = 2048, so it pads to a multiple of 128: 1024 + 128.
        assert_eq!(heights(SEGMENT_SIZE as usize + 1), vec![10, 7]);
    }

    #[test]
    fn an_empty_pack_cannot_be_prepared() {
        assert!(PreparedPack::new(&[]).is_err());
    }

    #[test]
    fn a_power_of_two_pack_is_one_node_whose_root_is_the_packs_merkle_root() {
        let bytes = vec![9u8; 4 * SEGMENT_SIZE as usize];
        let prepared = PreparedPack::new(&bytes).unwrap();

        // Storage nodes only accept segments whose proofs match the root the Flow
        // contract recorded, which it derives from these nodes.
        assert_eq!(prepared.submission.nodes.len(), 1);
        assert_eq!(prepared.submission.nodes[0].height, 12);
        assert_eq!(prepared.submission.nodes[0].root, prepared.tree.root());
    }

    /// What a fake storage node answers to each `zgs_uploadSegments` call.
    #[derive(Clone, Copy)]
    enum Answer {
        Accept,
        /// The node's error for a segment it already holds.
        Duplicate,
        /// A JSON-RPC error that is not a duplicate.
        Reject,
    }

    /// A fake storage node that records every segment uploaded to it.
    async fn fake_storage_node(
        shard_id: u64,
        num_shard: u64,
        answer: Answer,
    ) -> (
        mockito::ServerGuard,
        StorageNodeClient,
        Arc<Mutex<Vec<SegmentWithProof>>>,
    ) {
        let mut server = mockito::Server::new_async().await;
        let received = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        server
            .mock("POST", "/")
            .with_header("content-type", "application/json")
            .with_body_from_request(move |request| {
                let call: serde_json::Value =
                    serde_json::from_slice(request.body().unwrap()).unwrap();
                assert_eq!(call["method"], "zgs_uploadSegments");
                let segments: Vec<SegmentWithProof> =
                    serde_json::from_value(call["params"][0].clone()).unwrap();
                sink.lock().unwrap().extend(segments);
                let outcome = match answer {
                    Answer::Accept => serde_json::json!({ "result": null }),
                    Answer::Duplicate => serde_json::json!({ "error": {
                        "code": -32602,
                        "message": "Invalid params: root",
                        "data": "already uploaded and finalized",
                    } }),
                    Answer::Reject => serde_json::json!({ "error": {
                        "code": -32602,
                        "message": "Invalid params: proof",
                        "data": "invalid merkle proof",
                    } }),
                };
                let mut response = serde_json::json!({ "jsonrpc": "2.0", "id": call["id"] });
                response
                    .as_object_mut()
                    .unwrap()
                    .extend(outcome.as_object().unwrap().clone());
                response.to_string().into_bytes()
            })
            .expect_at_least(1)
            .create_async()
            .await;
        let client = StorageNodeClient::new(
            &server.url(),
            ShardConfig {
                shard_id,
                num_shard,
            },
        )
        .unwrap();
        (server, client, received)
    }

    fn file_info(pack: &PreparedPack<'_>, start_segment: u64) -> FileInfo {
        FileInfo {
            tx: Transaction {
                stream_ids: Vec::new(),
                data: Vec::new(),
                data_merkle_root: pack.tree.root(),
                start_entry_index: start_segment * SECTORS_PER_SEGMENT,
                size: pack.submission.length,
                seq: 77,
            },
            finalized: false,
            is_cached: false,
            uploaded_seg_num: 0,
        }
    }

    const NO_WAIT: Retry = Retry {
        attempts: 3,
        interval: Duration::ZERO,
    };

    #[tokio::test]
    async fn every_segment_reaches_the_node_of_its_shard_once_with_a_proof_that_checks_out() {
        // 25 whole segments and 1000 bytes more: 26 segments, the last cut to 4 sectors.
        let size = 25 * SEGMENT_SIZE as usize + 1000;
        let bytes: Vec<u8> = (0..size).map(|i| (i * 31 + 7) as u8).collect();
        let pack = PreparedPack::new(&bytes).unwrap();
        // The Pack starts at global segment 3, so shard 1 holds its even segments.
        let info = file_info(&pack, 3);
        let (_node0, shard0, got0) = fake_storage_node(0, 2, Answer::Accept).await;
        let (_node1, shard1, got1) = fake_storage_node(1, 2, Answer::Accept).await;

        upload_segments_with(&[shard0, shard1], &[info.clone(), info], &pack, NO_WAIT)
            .await
            .unwrap();

        let got0 = got0.lock().unwrap();
        let got1 = got1.lock().unwrap();
        assert!(got0.iter().all(|s| (s.index + 3) % 2 == 0));
        assert!(got1.iter().all(|s| (s.index + 3) % 2 == 1));
        let mut indexes: Vec<usize> = got0.iter().chain(got1.iter()).map(|s| s.index).collect();
        indexes.sort_unstable();
        assert_eq!(indexes, (0..26).collect::<Vec<_>>());
        for segment in got0.iter().chain(got1.iter()) {
            let start = segment.index * SEGMENT_SIZE as usize;
            let end = (start + SEGMENT_SIZE as usize).min(size);
            let mut expected = bytes[start..end].to_vec();
            expected.resize(expected.len().div_ceil(256) * 256, 0);
            assert_eq!(segment.data, expected, "segment {}", segment.index);
            assert_eq!(segment.file_size, size);
            assert_eq!(segment.root, pack.tree.root());
            // What a storage node checks before it accepts a segment.
            segment
                .validate()
                .unwrap_or_else(|e| panic!("segment {}: {e}", segment.index));
        }
    }

    #[tokio::test]
    async fn each_upload_call_carries_at_most_the_task_size_in_segments() {
        // One shard, so one node gets all 25 segments, in calls of up to 10.
        let size = 25 * SEGMENT_SIZE as usize;
        let bytes = vec![5u8; size];
        let pack = PreparedPack::new(&bytes).unwrap();
        let info = file_info(&pack, 0);
        let mut server = mockito::Server::new_async().await;
        let calls = server
            .mock("POST", "/")
            .with_body_from_request(|request| {
                let call: serde_json::Value =
                    serde_json::from_slice(request.body().unwrap()).unwrap();
                let segments = call["params"][0].as_array().unwrap().len();
                assert!((1..=UPLOAD_TASK_SIZE).contains(&segments), "{segments}");
                serde_json::json!({ "jsonrpc": "2.0", "id": call["id"], "result": null })
                    .to_string()
                    .into_bytes()
            })
            .expect(3)
            .create_async()
            .await;
        let node = StorageNodeClient::new(&server.url(), ShardConfig::default()).unwrap();

        upload_segments_with(&[node], &[info], &pack, NO_WAIT)
            .await
            .unwrap();

        calls.assert_async().await;
    }

    #[tokio::test]
    async fn a_node_that_already_holds_the_segments_counts_as_uploaded() {
        let bytes = vec![1u8; 3 * SEGMENT_SIZE as usize];
        let pack = PreparedPack::new(&bytes).unwrap();
        let (_node, client, got) = fake_storage_node(0, 1, Answer::Duplicate).await;

        upload_segments_with(&[client], &[file_info(&pack, 0)], &pack, NO_WAIT)
            .await
            .unwrap();

        // A duplicate is not retried.
        assert_eq!(got.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_rejected_upload_fails_without_a_retry() {
        let bytes = vec![1u8; 300];
        let pack = PreparedPack::new(&bytes).unwrap();
        let (_node, client, got) = fake_storage_node(0, 1, Answer::Reject).await;

        let err = upload_segments_with(&[client], &[file_info(&pack, 0)], &pack, NO_WAIT)
            .await
            .unwrap_err();

        assert!(
            format!("{err:#}").contains("invalid merkle proof"),
            "{err:#}"
        );
        assert_eq!(got.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_finalized_node_gets_no_segments() {
        let bytes = vec![1u8; 300];
        let pack = PreparedPack::new(&bytes).unwrap();
        let mut server = mockito::Server::new_async().await;
        let calls = server.mock("POST", "/").expect(0).create_async().await;
        let node = StorageNodeClient::new(&server.url(), ShardConfig::default()).unwrap();
        let mut info = file_info(&pack, 0);
        info.finalized = true;

        upload_segments_with(&[node], &[info], &pack, NO_WAIT)
            .await
            .unwrap();

        calls.assert_async().await;
    }

    fn http_status_error() -> slashfs_zg::Error {
        slashfs_zg::Error::HttpStatus {
            method: "zgs_getFileInfoByTxSeq",
            url: "http://node".to_string(),
            status: 502,
        }
    }

    #[tokio::test]
    async fn a_transport_failure_is_retried_until_it_succeeds() {
        let tries = AtomicU32::new(0);
        let got = with_retries(NO_WAIT, || async {
            if tries.fetch_add(1, Ordering::Relaxed) < 2 {
                Err(http_status_error())
            } else {
                Ok(7)
            }
        })
        .await
        .unwrap();
        assert_eq!(got, 7);
        assert_eq!(tries.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn a_transport_failure_gives_up_after_the_last_attempt() {
        let tries = AtomicU32::new(0);
        let err = with_retries(NO_WAIT, || async {
            tries.fetch_add(1, Ordering::Relaxed);
            Err::<(), _>(http_status_error())
        })
        .await
        .unwrap_err();
        assert!(matches!(err, slashfs_zg::Error::HttpStatus { .. }), "{err}");
        assert_eq!(tries.load(Ordering::Relaxed), NO_WAIT.attempts);
    }

    #[tokio::test]
    async fn a_json_rpc_error_is_not_retried() {
        let tries = AtomicU32::new(0);
        let err = with_retries(NO_WAIT, || async {
            tries.fetch_add(1, Ordering::Relaxed);
            Err::<(), _>(slashfs_zg::Error::Rpc {
                method: "zgs_uploadSegments",
                url: "http://node".to_string(),
                code: -32602,
                message: "Invalid params: root".to_string(),
                data: None,
            })
        })
        .await
        .unwrap_err();
        assert!(matches!(err, slashfs_zg::Error::Rpc { .. }), "{err}");
        assert_eq!(tries.load(Ordering::Relaxed), 1);
    }

    /// A fake storage node that serves sectors of `pack` (Flow transaction 77) if it
    /// `holds` them, and answers null otherwise, as a node outside the Pack's shard does.
    async fn fake_download_node(
        pack: &Arc<Vec<u8>>,
        holds: bool,
        shard: ShardConfig,
        expected_calls: usize,
    ) -> (mockito::ServerGuard, mockito::Mock, StorageNodeClient) {
        use base64::Engine as _;

        let mut server = mockito::Server::new_async().await;
        let pack = Arc::clone(pack);
        let mock = server
            .mock("POST", "/")
            .with_body_from_request(move |request| {
                let call: serde_json::Value =
                    serde_json::from_slice(request.body().unwrap()).unwrap();
                assert_eq!(call["method"], "zgs_downloadSegmentByTxSeq");
                assert_eq!(call["params"][0], 77);
                let start = call["params"][1].as_u64().unwrap() as usize * 256;
                let end = call["params"][2].as_u64().unwrap() as usize * 256;
                let result = if holds {
                    let mut sectors = pack[start..end.min(pack.len())].to_vec();
                    sectors.resize(end - start, 0);
                    serde_json::json!(base64::engine::general_purpose::STANDARD.encode(sectors))
                } else {
                    serde_json::Value::Null
                };
                serde_json::json!({ "jsonrpc": "2.0", "id": call["id"], "result": result })
                    .to_string()
                    .into_bytes()
            })
            .expect(expected_calls)
            .create_async()
            .await;
        let client = StorageNodeClient::new(&server.url(), shard).unwrap();
        (server, mock, client)
    }

    fn pack_bytes(size: usize) -> Arc<Vec<u8>> {
        Arc::new((0..size).map(|i| (i * 13 + 1) as u8).collect())
    }

    #[tokio::test]
    async fn a_read_asks_only_the_node_whose_shard_holds_the_segment() {
        let bytes = pack_bytes(2 * SEGMENT_SIZE as usize);
        // The Pack starts at global segment 5, so its segment 1 is global segment 6, which
        // shard 0 of 2 holds.
        let (_a, asked, shard0) = fake_download_node(
            &bytes,
            true,
            ShardConfig {
                shard_id: 0,
                num_shard: 2,
            },
            1,
        )
        .await;
        let (_b, skipped, shard1) = fake_download_node(
            &bytes,
            true,
            ShardConfig {
                shard_id: 1,
                num_shard: 2,
            },
            0,
        )
        .await;
        let route = PackRoute::new(
            5 * SECTORS_PER_SEGMENT,
            bytes.len() as u64,
            vec![shard1, shard0],
        );
        let req = SegmentRequest {
            segment: 1,
            skip: 300,
            take: 600,
        };

        let got = fetch_piece(&route, TxSeq(77), req).await.unwrap();

        let start = SEGMENT_SIZE as usize + 300;
        assert_eq!(got, bytes[start..start + 600]);
        asked.assert_async().await;
        skipped.assert_async().await;
    }

    #[tokio::test]
    async fn a_read_falls_back_to_the_next_node_when_one_does_not_hold_the_segment() {
        let bytes = pack_bytes(1000);
        let (_a, empty_asked, empty) =
            fake_download_node(&bytes, false, ShardConfig::default(), 1).await;
        let (_b, full_asked, full) =
            fake_download_node(&bytes, true, ShardConfig::default(), 1).await;
        let route = PackRoute::new(0, bytes.len() as u64, vec![empty, full]);
        let req = SegmentRequest {
            segment: 0,
            skip: 900,
            take: 100,
        };

        let got = fetch_piece(&route, TxSeq(77), req).await.unwrap();

        assert_eq!(got, bytes[900..1000]);
        empty_asked.assert_async().await;
        full_asked.assert_async().await;
    }

    #[tokio::test]
    async fn a_read_that_no_node_holds_names_the_segment() {
        let bytes = pack_bytes(1000);
        let (_a, _asked, empty) =
            fake_download_node(&bytes, false, ShardConfig::default(), 1).await;
        let route = PackRoute::new(0, bytes.len() as u64, vec![empty]);
        let req = SegmentRequest {
            segment: 0,
            skip: 0,
            take: 10,
        };

        let err = fetch_piece(&route, TxSeq(77), req).await.unwrap_err();

        assert!(
            err.to_string()
                .contains("no storage node holds segment 0 of Pack 77"),
            "{err:#}"
        );
    }

    #[test]
    fn a_small_range_asks_only_for_its_sectors() {
        let req = SegmentRequest {
            segment: 2,
            skip: 300,
            take: 100,
        };
        // Bytes [300, 400) of segment 2 sit in sector 1 of that segment.
        assert_eq!(entry_range(req), (2 * 1024 + 1, 2 * 1024 + 2));
    }

    #[test]
    fn a_range_crossing_a_sector_boundary_asks_for_both_sectors() {
        let req = SegmentRequest {
            segment: 0,
            skip: 250,
            take: 10,
        };
        assert_eq!(entry_range(req), (0, 2));
    }

    #[test]
    fn a_whole_segment_asks_for_every_sector_in_it() {
        let req = SegmentRequest {
            segment: 1,
            skip: 0,
            take: SEGMENT_SIZE,
        };
        assert_eq!(entry_range(req), (1024, 2048));
    }
}
