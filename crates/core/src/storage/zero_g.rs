//! The persistent 0G Storage backend (SPEC §4.1, §5.4, §5.5).
//!
//! [`ZeroGStorage`] commits Packs to a real 0G network with the official Rust SDK and
//! reads byte ranges back through storage-node segment RPC, so a Drive seeded in one
//! process can be read in another.
//!
//! - **Commit:** all of a Commit's Packs go in one Flow `batchSubmit` (ADR-0004), each
//!   tagged with the Drive ID (SPEC §5.2). The call returns once every Pack is finalized
//!   on the storage nodes. The sequence numbers come from the transaction's `Submit`
//!   events, and are checked against each Pack's Merkle root.
//! - **Read:** a range is split into per-segment calls (see
//!   [`plan_segments`](super::plan_segments)), each asking only for the 256-byte sectors
//!   that cover it with `zgs_downloadSegmentByTxSeq`. The calls run in parallel and each
//!   goes to a node whose shard holds that segment (SPEC §5.4). The indexer gateway is not
//!   used.
//!
//! Until the Relayer exists (SPEC §4.2), a dev wallet signs and pays for submissions. Only
//! [`commit`](Storage::commit) needs it, so a read-only backend needs no key.
//!
//! The SDK is async; this type owns a Tokio runtime and blocks on it, so the [`Storage`]
//! trait stays synchronous. Do not call it from inside another Tokio runtime.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow, bail, ensure};
use ethers::contract::parse_log;
use ethers::providers::{Http, Middleware, Provider};
use ethers::signers::{LocalWallet, Signer};
use ethers::types::{Address, TransactionReceipt, U256};
use futures::future::try_join_all;
use zg_storage_client::cmd::upload::{BatchUploadOption, FinalityRequirement, UploadOption};
use zg_storage_client::common::shard::ShardedNode;
use zg_storage_client::contracts::flow::SubmitFilter;
use zg_storage_client::core::dataflow::IterableData;
use zg_storage_client::core::in_mem::DataInMemory;
use zg_storage_client::indexer::client::IndexerClient;
use zg_storage_client::node::client_zgs::ZgsClient;
use zg_storage_client::transfer::uploader::{Uploader, Web3Client};

use crate::error::{Error, Result};
use crate::pack::Pack;

use super::{SECTOR_SIZE, SECTORS_PER_SEGMENT, SegmentRequest, Storage, TxSeq, plan_segments};

/// Segments per storage-node upload call (the SDK default).
const UPLOAD_TASK_SIZE: u64 = 10;

/// The longest one [`read_range`](Storage::read_range) may take. A mount gives up on a
/// read after 4 s (SPEC §5.4), but the fetch behind it holds a reader thread, and while
/// it runs every later request for the same item joins it. Without this bound a dropped
/// connection keeps a Chunk failing until the HTTP client's own timeout, well after the
/// network is back.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Where a 0G network's services live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroGConfig {
    /// The EVM JSON-RPC endpoint the Flow transaction goes to.
    pub evm_rpc: String,
    /// The storage indexer, used only to discover storage nodes (SPEC §5.4).
    pub indexer: String,
}

impl ZeroGConfig {
    /// The 0G-Galileo testnet, for development (SPEC §2).
    #[must_use]
    pub fn galileo() -> Self {
        Self {
            evm_rpc: "https://evmrpc-testnet.0g.ai".to_string(),
            indexer: "https://indexer-storage-testnet-turbo.0g.ai".to_string(),
        }
    }

    /// 0G mainnet, for the alpha (SPEC §2).
    #[must_use]
    pub fn mainnet() -> Self {
        Self {
            evm_rpc: "https://evmrpc.0g.ai".to_string(),
            indexer: "https://indexer-storage-turbo.0g.ai".to_string(),
        }
    }
}

/// A [`Storage`] backed by a real 0G network.
pub struct ZeroGStorage {
    runtime: tokio::runtime::Runtime,
    config: ZeroGConfig,
    /// The dev wallet's private key (hex). Never logged. It is a plain `String` (not
    /// zeroized) because it only ever holds a test-network dev key until the Relayer
    /// signs submissions instead (SPEC §4.2).
    wallet_key: Option<String>,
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

impl ZeroGStorage {
    /// Connects to the 0G network in `config` and discovers its storage nodes.
    ///
    /// `wallet_key` is the hex private key of the dev wallet that pays for Commits. Pass
    /// `None` for a read-only backend; [`commit`](Storage::commit) then fails.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] if the runtime cannot start, the indexer cannot be
    /// reached, or it lists no usable storage nodes.
    pub fn connect(config: ZeroGConfig, wallet_key: Option<String>) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::Storage(format!("starting the 0G runtime: {e}")))?;
        let (indexer, trusted) = runtime
            .block_on(discover(&config.indexer))
            .map_err(storage_error)?;
        Ok(Self {
            runtime,
            config,
            wallet_key,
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
        let key = self
            .wallet_key
            .as_deref()
            .context("committing to 0G needs a dev wallet key")?;
        ensure!(!packs.is_empty(), "a Commit needs at least one Pack");

        let web3 = connect_wallet(&self.config.evm_rpc, key).await?;
        // One node per shard, so every segment has somewhere to go.
        let clients = self
            .indexer
            .select_nodes(1, &[])
            .await
            .context("selecting storage nodes for upload")?;
        let first_client = clients
            .first()
            .context("the 0G indexer offered no storage nodes for upload")?;
        let flow_address = first_client
            .get_status()
            .await
            .context("reading the storage node's network identity")?
            .network_identity
            .flow_address;
        // `Uploader::new` also checks the chain ID matches the storage node's.
        let uploader = Uploader::new(web3.clone(), clients.clone())
            .await
            .context("connecting the uploader")?;

        let pack_data = packs
            .iter()
            .map(|p| {
                DataInMemory::new(p.bytes().to_vec()).map(|d| Arc::new(d) as Arc<dyn IterableData>)
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        let per_pack = UploadOption {
            tags: drive_id.to_vec(),
            finality_required: FinalityRequirement::FileFinalized,
            task_size: UPLOAD_TASK_SIZE,
            expected_replica: 1,
            skip_tx: false,
            fee: U256::zero(),
            nonce: U256::zero(),
        };
        let opt = BatchUploadOption {
            fee: U256::zero(),
            nonce: U256::zero(),
            data_options: vec![per_pack; packs.len()],
            task_size: UPLOAD_TASK_SIZE,
        };
        let (tx_hash, roots) = uploader
            .batch_upload(pack_data, true, &opt)
            .await
            .context("uploading Packs")?;

        let receipt = web3
            .get_transaction_receipt(tx_hash)
            .await
            .context("fetching the Flow transaction receipt")?
            .with_context(|| format!("no receipt for Flow transaction {tx_hash:?}"))?;
        let seqs = submission_indices(&receipt, flow_address)?;
        ensure!(
            seqs.len() == packs.len(),
            "Flow transaction {tx_hash:?} has {} Submit events for {} Packs",
            seqs.len(),
            packs.len()
        );

        // Confirm each sequence number names the Pack we built, and remember the nodes we
        // uploaded to: they hold the Pack before the indexer knows about it.
        let nodes = merge_nodes(&clients, &self.trusted);
        for ((&seq, root), pack) in seqs.iter().zip(&roots).zip(packs) {
            let info = first_client
                .get_file_info_by_tx_seq(seq.0)
                .await
                .with_context(|| format!("reading Pack {}", seq.0))?
                .with_context(|| format!("Pack {} is not on the storage node", seq.0))?;
            ensure!(
                info.tx.data_merkle_root == *root,
                "Pack {} has Merkle root {:?}, expected {root:?}",
                seq.0,
                info.tx.data_merkle_root
            );
            ensure!(
                info.tx.size == pack.len(),
                "Pack {} has the wrong size",
                seq.0
            );
            self.remember(
                seq,
                PackRoute::new(info.tx.start_entry_index, info.tx.size, nodes.clone()),
            );
        }
        Ok(seqs)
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

/// Builds a signing client for the dev wallet on the chain at `rpc`.
async fn connect_wallet(rpc: &str, key: &str) -> anyhow::Result<Web3Client> {
    let provider =
        Provider::<Http>::try_from(rpc).with_context(|| format!("bad EVM RPC URL {rpc}"))?;
    let chain_id = provider
        .get_chainid()
        .await
        .with_context(|| format!("reading the chain ID from {rpc}"))?;
    // Do not attach the parse error: it could echo part of the key.
    let wallet: LocalWallet = key
        .trim()
        .parse()
        .map_err(|_| anyhow!("the dev wallet key is not a valid hex private key"))?;
    let wallet = wallet.with_chain_id(chain_id.as_u64());
    Ok(Arc::new(ethers::middleware::SignerMiddleware::new(
        provider, wallet,
    )))
}

/// Reads the Flow `Submit` events from a Commit's receipt, in submission order. Each
/// event's submission index is the Pack's transaction sequence number.
fn submission_indices(receipt: &TransactionReceipt, flow: Address) -> anyhow::Result<Vec<TxSeq>> {
    receipt
        .logs
        .iter()
        .filter(|log| log.address == flow)
        .filter_map(|log| parse_log::<SubmitFilter>(log.clone()).ok())
        .map(|event| {
            ensure!(
                event.submission_index <= U256::from(u64::MAX),
                "submission index {} does not fit in 64 bits",
                event.submission_index
            );
            Ok(TxSeq(event.submission_index.as_u64()))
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
