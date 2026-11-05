//! The persistent 0G Storage backend (SPEC §4.1, §5.4, §5.5).
//!
//! [`ZeroGStorage`] commits Packs to a real 0G network and reads byte ranges back through
//! storage-node segment RPC, so a Drive seeded in one process can be read in another.
//!
//! - **Commit** (SPEC §5.5 step 4): each Pack's 0G Merkle tree is computed here, and the
//!   [Relayer](crate::relayer) gets each Pack's `length` and submission `nodes`. It sends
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
//! The Merkle tree, segment proofs and storage-node RPC still come from the official Rust
//! SDK, without its wallet-bound `Uploader`; ADR-0007 replaces the SDK with `proofs-zg`.
//!
//! The SDK is async; this type owns a Tokio runtime and blocks on it, so the [`Storage`]
//! trait stays synchronous. Do not call it from inside another Tokio runtime.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};
use ethers::types::Address;
use futures::StreamExt;
use futures::future::try_join_all;
use zg_storage_client::common::shard::{ShardedNode, check_replica};
use zg_storage_client::core::dataflow::{
    DEFAULT_CHUNK_SIZE, DEFAULT_SEGMENT_MAX_CHUNKS, DEFAULT_SEGMENT_SIZE, IterableData,
    merkle_tree, read_at, segment_range,
};
use zg_storage_client::core::flow::Flow;
use zg_storage_client::core::in_mem::DataInMemory;
use zg_storage_client::core::merkle::tree::Tree;
use zg_storage_client::indexer::client::IndexerClient;
use zg_storage_client::node::client_zgs::ZgsClient;
use zg_storage_client::node::types::{FileInfo, SegmentWithProof};

use crate::error::{Error, Result};
use crate::pack::Pack;
use crate::relayer::{PackSubmission, RelayerClient, SubmissionNode};

use super::{SECTOR_SIZE, SECTORS_PER_SEGMENT, SegmentRequest, Storage, TxSeq, plan_segments};

/// Segments per storage-node upload call (the SDK default).
const UPLOAD_TASK_SIZE: u64 = 10;

/// Packs of one Commit that upload at the same time (the SDK's default batch).
const PACKS_IN_FLIGHT: usize = 10;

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
    relayer: Option<RelayerClient>,
    indexer: IndexerClient,
    /// The indexer's trusted storage nodes, the fallback for every read.
    trusted: Vec<ZgsClient>,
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
    nodes: Vec<ZgsClient>,
}

/// A Pack ready to Commit: its bytes as 0G data, its Merkle tree, and what the Relayer
/// needs to submit it.
struct PreparedPack {
    data: Arc<DataInMemory>,
    tree: Tree,
    submission: PackSubmission,
}

impl PreparedPack {
    /// Computes a Pack's 0G Merkle tree and submission `nodes`. Only the client can,
    /// because the Relayer never sees Pack bytes (SPEC §4.2).
    async fn new(bytes: &[u8]) -> anyhow::Result<Self> {
        let data = Arc::new(DataInMemory::new(bytes.to_vec())?);
        let tree = merkle_tree(Arc::clone(&data) as Arc<dyn IterableData>)
            .await
            .context("computing a Pack's Merkle tree")?;
        // The Relayer sets the tags and the submitter, so neither is filled in here.
        let submission = Flow::new(Arc::clone(&data) as Arc<dyn IterableData>, Vec::new())
            .create_submission(Address::zero())
            .await
            .context("computing a Pack's submission nodes")?;
        let nodes = submission
            .data
            .nodes
            .iter()
            .map(|node| {
                Ok(SubmissionNode {
                    root: node.root,
                    height: u32::try_from(node.height.as_u64())
                        .context("a submission node is impossibly tall")?,
                })
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(Self {
            data,
            tree,
            submission: PackSubmission {
                length: bytes.len() as u64,
                nodes,
            },
        })
    }
}

impl ZeroGStorage {
    /// Connects to the 0G network in `config` and discovers its storage nodes.
    ///
    /// `relayer` pays for Commits on behalf of the signed-in user. Pass `None` for a
    /// read-only backend; [`commit`](Storage::commit) then fails.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] if the runtime cannot start, the indexer cannot be
    /// reached, or it lists no usable storage nodes.
    pub fn connect(config: ZeroGConfig, relayer: Option<RelayerClient>) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::Storage(format!("starting the 0G runtime: {e}")))?;
        let (indexer, trusted) = runtime
            .block_on(discover(&config.indexer))
            .map_err(storage_error)?;
        Ok(Self {
            runtime,
            relayer,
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
        let relayer = self
            .relayer
            .as_ref()
            .context("committing to 0G needs a Relayer sign-in")?;
        ensure!(!packs.is_empty(), "a Commit needs at least one Pack");

        let prepared = try_join_all(packs.iter().map(|p| PreparedPack::new(p.bytes()))).await?;
        let submissions: Vec<PackSubmission> =
            prepared.iter().map(|p| p.submission.clone()).collect();
        let landed = relayer.submit_commit(drive_id, &submissions).await?;
        ensure!(
            landed.tx_seqs.len() == packs.len(),
            "the Relayer returned {} sequence numbers for {} Packs",
            landed.tx_seqs.len(),
            packs.len()
        );

        // One node per shard, so every segment has somewhere to go.
        let clients = self
            .indexer
            .select_nodes(1, &[])
            .await
            .context("selecting storage nodes for upload")?;
        let shards: Vec<_> = clients.iter().map(|c| c.shard_config().clone()).collect();
        ensure!(
            !clients.is_empty() && check_replica(&shards, 1),
            "the 0G indexer offered no set of storage nodes that covers every shard"
        );
        // The nodes we upload to hold each Pack before the indexer knows about it.
        let nodes = merge_nodes(&clients, &self.trusted);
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
            .get_file_locations(info.tx.data_merkle_root)
            .await
        {
            Ok(Some(found)) => clients_for(found).await,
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
async fn discover(indexer_url: &str) -> anyhow::Result<(IndexerClient, Vec<ZgsClient>)> {
    let indexer = IndexerClient::new(indexer_url)
        .await
        .with_context(|| format!("connecting to the 0G indexer at {indexer_url}"))?;
    let nodes = indexer
        .get_shard_nodes()
        .await
        .context("listing storage nodes")?;
    let trusted = clients_for(nodes.trusted.unwrap_or_default()).await;
    ensure!(
        !trusted.is_empty(),
        "the 0G indexer at {indexer_url} lists no usable storage nodes"
    );
    Ok((indexer, trusted))
}

/// Waits until every upload node has the log entry for Pack `seq`, and checks that it names
/// the Pack we built. Returns each node's view of it, in `clients` order.
async fn wait_for_log_entry(
    clients: &[ZgsClient],
    seq: TxSeq,
    pack: &PreparedPack,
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
                    "Pack {} has Merkle root {:?}, expected {root:?}",
                    seq.0,
                    info.tx.data_merkle_root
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
async fn wait_until_finalized(clients: &[ZgsClient], seq: TxSeq) -> anyhow::Result<()> {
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

async fn file_infos(clients: &[ZgsClient], seq: TxSeq) -> anyhow::Result<Vec<Option<FileInfo>>> {
    try_join_all(clients.iter().map(|c| async move {
        c.get_file_info_by_tx_seq(seq.0)
            .await
            .with_context(|| format!("asking {} about Pack {}", c.url, seq.0))
    }))
    .await
}

/// Uploads a Pack's segments, with their proofs, to the nodes whose shards hold them. This
/// is plain storage-node RPC and needs no wallet (SPEC §7). `infos` is each node's
/// [`FileInfo`] for the Pack, in `clients` order.
///
/// It follows the SDK's segment uploader: each node gets the segments of its shard, up to
/// [`UPLOAD_TASK_SIZE`] per call, and nodes that already finalized the Pack get none.
async fn upload_segments(
    clients: &[ZgsClient],
    infos: &[FileInfo],
    pack: &PreparedPack,
) -> anyhow::Result<()> {
    let mut tasks = Vec::new();
    for (client, info) in clients.iter().zip(infos) {
        if info.finalized {
            continue;
        }
        let shard = client.shard_config();
        let (first, last) =
            segment_range(info.tx.start_entry_index as usize, info.tx.size as usize);
        let (first, last) = (first as u64, last as u64);
        // Segment numbers are global for sharding, and Pack-relative in the upload.
        let mut global = shard.next_segment_index(first);
        while global <= last {
            tasks.push((client, global - first, shard.num_shard));
            global += shard.num_shard * UPLOAD_TASK_SIZE;
        }
    }
    try_join_all(tasks.into_iter().map(|(client, start, step)| async move {
        let segments = segment_batch(pack, start, step)?;
        if segments.is_empty() {
            return Ok(());
        }
        match client.upload_segments(&segments).await {
            Err(e) if !is_duplicate_error(&e.to_string()) => Err(anyhow::Error::new(e)
                .context(format!("uploading segments of a Pack to {}", client.url))),
            _ => Ok(()),
        }
    }))
    .await?;
    Ok(())
}

/// Up to [`UPLOAD_TASK_SIZE`] segments of a Pack with their proofs: segment `start`, then
/// every `step`th one after it. The last segment of the Pack is cut to its whole sectors.
fn segment_batch(
    pack: &PreparedPack,
    start: u64,
    step: u64,
) -> anyhow::Result<Vec<SegmentWithProof>> {
    let data = pack.data.as_ref();
    let num_chunks = data.num_chunks() as usize;
    let mut segments = Vec::new();
    let mut index = start as usize;
    for _ in 0..UPLOAD_TASK_SIZE {
        let first_chunk = index * DEFAULT_SEGMENT_MAX_CHUNKS;
        if first_chunk >= num_chunks {
            break;
        }
        let mut bytes = read_at(
            data,
            DEFAULT_SEGMENT_SIZE,
            (index * DEFAULT_SEGMENT_SIZE) as i64,
            data.padded_size(),
        )?;
        let is_last = first_chunk + bytes.len() / DEFAULT_CHUNK_SIZE >= num_chunks;
        if is_last {
            bytes.truncate(DEFAULT_CHUNK_SIZE * (num_chunks - first_chunk));
        }
        segments.push(SegmentWithProof {
            root: pack.tree.root(),
            data: bytes,
            index,
            proof: pack.tree.proof_at(index),
            file_size: data.size() as usize,
        });
        if is_last {
            break;
        }
        index += step as usize;
    }
    Ok(segments)
}

/// Storage nodes answer a repeated segment upload with an error; it is not one.
fn is_duplicate_error(message: &str) -> bool {
    message.contains("already uploaded and finalized")
        || message.contains("segment has already been uploaded or is being uploaded")
}

/// Fetches one segment-bounded piece of a range from whichever node serves it.
async fn fetch_piece(
    route: &PackRoute,
    tx_seq: TxSeq,
    req: SegmentRequest,
) -> anyhow::Result<Vec<u8>> {
    let (start_entry, end_entry) = entry_range(req);
    let want = ((end_entry - start_entry) * SECTOR_SIZE) as usize;
    let global_segment = route.start_segment + req.segment;

    let mut last_error = None;
    for node in &route.nodes {
        if !node.shard_config().has_segment(global_segment) {
            continue;
        }
        match node
            .download_segment_by_tx_seq(tx_seq.0, start_entry, end_entry)
            .await
        {
            Ok(Some(segment)) if segment.0.len() == want => {
                let skip = (req.skip % SECTOR_SIZE) as usize;
                return Ok(segment.0[skip..skip + req.take as usize].to_vec());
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
    fn new(start_entry_index: u64, size: u64, nodes: Vec<ZgsClient>) -> Self {
        Self {
            start_segment: start_entry_index / SECTORS_PER_SEGMENT,
            size,
            nodes,
        }
    }
}

/// Builds clients from indexer node records, skipping any with a bad URL or shard config.
async fn clients_for(nodes: Vec<ShardedNode>) -> Vec<ZgsClient> {
    let built = futures::future::join_all(
        nodes
            .into_iter()
            .filter(|n| n.config.is_valid())
            .map(|n| async move { ZgsClient::new_with_shard_config(&n.url, n.config).await }),
    )
    .await;
    built
        .into_iter()
        .filter_map(std::result::Result::ok)
        .collect()
}

/// `first` then `rest`, without repeating a node.
fn merge_nodes(first: &[ZgsClient], rest: &[ZgsClient]) -> Vec<ZgsClient> {
    let mut out: Vec<ZgsClient> = Vec::with_capacity(first.len() + rest.len());
    for node in first.iter().chain(rest) {
        if !out.iter().any(|n| n.url == node.url) {
            out.push(node.clone());
        }
    }
    out
}

/// Turns a backend error into the engine's, keeping the whole cause chain as text.
///
/// The SDK reports every failure as `anyhow::Error`, so this module uses `anyhow`
/// internally to add context, and the public API still only exposes [`Error`].
fn storage_error(err: anyhow::Error) -> Error {
    Error::Storage(format!("{err:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::SEGMENT_SIZE;

    fn heights(pack_bytes: usize) -> Vec<u32> {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let bytes: Vec<u8> = (0..pack_bytes).map(|i| (i * 7 + 3) as u8).collect();
        let prepared = rt.block_on(PreparedPack::new(&bytes)).unwrap();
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

    /// A fake storage node that records every segment uploaded to it.
    async fn fake_storage_node(
        shard_id: u64,
        num_shard: u64,
    ) -> (
        mockito::ServerGuard,
        ZgsClient,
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
                serde_json::json!({ "jsonrpc": "2.0", "id": call["id"], "result": null })
                    .to_string()
                    .into_bytes()
            })
            .expect_at_least(1)
            .create_async()
            .await;
        let client = ZgsClient::new_with_shard_config(
            &server.url(),
            zg_storage_client::common::shard::ShardConfig {
                shard_id,
                num_shard,
            },
        )
        .await
        .unwrap();
        (server, client, received)
    }

    #[tokio::test]
    async fn every_segment_reaches_the_node_of_its_shard_once_with_a_proof_that_checks_out() {
        // 25 whole segments and 1000 bytes more: 26 segments, the last cut to 4 sectors.
        let size = 25 * SEGMENT_SIZE as usize + 1000;
        let bytes: Vec<u8> = (0..size).map(|i| (i * 31 + 7) as u8).collect();
        let pack = PreparedPack::new(&bytes).await.unwrap();
        // The Pack starts at global segment 3, so shard 1 holds its even segments.
        let info = FileInfo {
            tx: zg_storage_client::node::types::Transaction {
                stream_ids: Vec::new(),
                data: Vec::new(),
                data_merkle_root: pack.tree.root(),
                start_entry_index: 3 * SECTORS_PER_SEGMENT,
                size: size as u64,
                seq: 77,
            },
            finalized: false,
            is_cached: false,
            uploaded_seg_num: 0,
        };
        let (_node0, shard0, got0) = fake_storage_node(0, 2).await;
        let (_node1, shard1, got1) = fake_storage_node(1, 2).await;

        upload_segments(&[shard0, shard1], &[info.clone(), info], &pack)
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
            // What a storage node checks before it accepts a segment.
            let (segment_root, segments) = zg_storage_client::core::dataflow::padded_segment_root(
                segment.index as u64,
                &segment.data,
                size as u64,
            );
            segment
                .proof
                .validate_hash(
                    pack.tree.root(),
                    segment_root,
                    segment.index as u64,
                    segments,
                )
                .unwrap_or_else(|e| panic!("segment {}: {e}", segment.index));
        }
    }

    #[test]
    fn a_power_of_two_pack_is_one_node_whose_root_is_the_packs_merkle_root() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let bytes = vec![9u8; 4 * SEGMENT_SIZE as usize];
        let prepared = rt.block_on(PreparedPack::new(&bytes)).unwrap();

        // Storage nodes only accept segments whose proofs match the root the Flow
        // contract recorded, which it derives from these nodes.
        assert_eq!(prepared.submission.nodes.len(), 1);
        assert_eq!(prepared.submission.nodes[0].height, 12);
        assert_eq!(
            prepared.submission.nodes[0].root,
            prepared.tree.root().to_fixed_bytes()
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
