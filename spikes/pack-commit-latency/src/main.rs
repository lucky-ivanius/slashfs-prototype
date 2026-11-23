//! Phase 0 throwaway spike for proofs issue #3: Pack Commit latency on 0G.
//!
//! This measures how long each step of a Commit takes (SPEC §5.5 step 4) when a
//! 64 MiB Pack is uploaded to 0G Storage with the official Rust SDK, and compares
//! one `batchSubmit` of two Packs against two single submissions. It is deliberately
//! standalone and throwaway (SPEC §4.1) — delete it once Phase 0 is signed off.
//!
//! The retention question in the issue (does data expire, what does renewal cost)
//! is answered from 0G's contracts, not from this binary — see FINDINGS.md.
//!
//! The Commit steps, as the SPEC describes them:
//!   1. Build the Pack and compute its Merkle root locally.
//!   2. Submit the Flow transaction (the Coordinator's job in production; here we sign
//!      directly with `--key` because the spike has no Coordinator).
//!   3. Wait for the transaction receipt.
//!   4. Wait for the storage nodes to see the log entry.
//!   5. Upload the Pack's 256 KiB segments.
//!   6. Wait until the Pack is finalized.
//!
//! The Head compare-and-swap (step 4.6 of the SPEC pipeline) belongs to the Coordinator, so
//! it is out of scope for this spike.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use ethers::types::{TransactionReceipt, U256};
use rand::RngCore;

use zg_storage_client::{
    cmd::upload::{FinalityRequirement, UploadOption},
    common::blockchain::contract::RetryOption,
    common::blockchain::rpc::must_new_web3,
    common::options::init_global_config,
    contracts::flow::Submission,
    core::dataflow::{merkle_tree, IterableData},
    core::flow::Flow,
    core::in_mem::DataInMemory,
    node::client_zgs::must_new_zgs_clients,
    transfer::uploader::Uploader,
};

/// 0G network presets. Endpoints come from the 0G docs (docs.0g.ai) and the
/// 0gfoundation/awesome-0g README, checked November 2026.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum Network {
    /// 0G-Galileo-Testnet, chain id 16601.
    Galileo,
    /// 0G-Aristotle mainnet, chain id 16661.
    Mainnet,
}

impl Network {
    fn default_rpc(&self) -> &'static str {
        match self {
            Network::Galileo => "https://evmrpc-testnet.0g.ai",
            Network::Mainnet => "https://evmrpc.0g.ai",
        }
    }

    fn default_indexer(&self) -> &'static str {
        match self {
            // Mainnet "turbo" indexer; testnet turbo indexer. Both are the
            // high-throughput tier the SPEC's 30 MB/s target assumes.
            Network::Galileo => "https://indexer-storage-testnet-turbo.0g.ai",
            Network::Mainnet => "https://indexer-storage-turbo.0g.ai",
        }
    }
}

#[derive(Parser, Debug)]
#[command(about = "proofs issue #3 spike: time each step of a Pack Commit on 0G")]
struct Args {
    /// Which 0G network to measure. Run the spike against both, per SPEC §9.
    #[arg(long, value_enum)]
    network: Network,

    /// Sponsor wallet private key (hex, 0x-optional). Needs 0G for gas + storage fee.
    /// In production the Coordinator holds this (SPEC §4.2); the spike signs directly.
    #[arg(long, env = "PROOFS_SPIKE_KEY")]
    key: String,

    /// EVM RPC URL. Defaults to the network preset.
    #[arg(long)]
    rpc: Option<String>,

    /// One or more storage-node URLs (comma-separated). If omitted, node discovery
    /// is left to the storage-node list the indexer would return — but the SDK's
    /// low-level Uploader needs explicit nodes, so pass at least one.
    #[arg(long, value_delimiter = ',')]
    node: Vec<String>,

    /// Indexer URL (reported for reference; node selection in this spike uses --node).
    #[arg(long)]
    indexer: Option<String>,

    /// Pack size in MiB. SPEC default cap is 64 MiB (SPEC §6).
    #[arg(long, default_value_t = 64)]
    pack_mib: usize,

    /// Segments per upload RPC batch (SDK `task_size`).
    #[arg(long, default_value_t = 10)]
    task_size: u64,

    /// Skip the `batchSubmit`-of-two-Packs comparison (issue #3 runs it by default).
    #[arg(long, default_value_t = false)]
    no_batch: bool,
}

/// Timings for one Commit, in the order the SPEC lists the steps.
#[derive(Default)]
struct StepTimings {
    build_pack: Duration,
    submit_tx: Duration,
    wait_receipt: Duration,
    wait_log_entry: Duration,
    upload_segments: Duration,
    wait_finalized: Duration,
}

impl StepTimings {
    fn total(&self) -> Duration {
        self.build_pack
            + self.submit_tx
            + self.wait_receipt
            + self.wait_log_entry
            + self.upload_segments
            + self.wait_finalized
    }

    fn report(&self, label: &str) {
        println!("\n=== {label} ===");
        row("1. build Pack + Merkle root", self.build_pack);
        row("2. submit Flow tx", self.submit_tx);
        row("3. wait for receipt", self.wait_receipt);
        row("4. wait for log entry (storage nodes)", self.wait_log_entry);
        row("5. upload segments (+ one SDK Merkle rebuild)", self.upload_segments);
        row("6. wait until finalized", self.wait_finalized);
        row("TOTAL (local build to finalized)", self.total());

        // Honest framing of the verdict:
        //  - SPEC §9's metric is "Commit, start to Head moved \u{2264} 10 s". This TOTAL is a
        //    *lower bound* on that metric: it omits the 2 s Pending-idle trigger that
        //    starts a Commit (SPEC §5.5 step 3) and the Head compare-and-swap (step 4.6,
        //    the Coordinator's job). A PASS here does not guarantee the full Commit passes.
        //  - Steps 4 and 6 each inherit a ~1 s floor from the SDK's poll-before-check
        //    loop (sleep 1 s, then query); that is polling granularity, not 0G latency.
        //  - Step 5 includes one redundant full-Pack Merkle rebuild and a log-existence
        //    RPC that the SDK's upload() does internally; see `upload_overhead`.
        let target = Duration::from_secs(10);
        let verdict = if self.total() <= target { "PASS" } else { "MISS" };
        println!(
            "   vs SPEC §9 (\u{2264} 10 s, this TOTAL is a LOWER BOUND on \"start to Head moved\")  ->  {verdict} ({:?})",
            self.total()
        );
        println!("   note: steps 4 & 6 carry a ~1 s SDK poll floor each; step 5 includes a Merkle rebuild.");
    }
}

fn row(label: &str, d: Duration) {
    println!("   {label:<40} {:>10.3} s", d.as_secs_f64());
}

/// Build a Pack-sized buffer of random bytes. Random, not zeros, so the data is
/// not deduplicated away and the segment upload actually moves bytes. In production
/// a Pack is ciphertext (SPEC §5.2), which is also incompressible/random-looking.
fn random_pack(size_bytes: usize) -> Arc<DataInMemory> {
    let mut buf = vec![0u8; size_bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    Arc::new(DataInMemory::new(buf).expect("non-empty pack"))
}

/// A random 32-byte Drive ID carried in the 0G tag, so the Head could be rebuilt
/// from the chain later (SPEC §5.2). The spike just needs a plausible tag.
fn drive_id_tag() -> Vec<u8> {
    let mut id = vec![0u8; 32];
    rand::thread_rng().fill_bytes(&mut id);
    id
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    if args.node.is_empty() {
        anyhow::bail!(
            "pass at least one --node storage URL. Discover one from the indexer at {} \
             (e.g. its /nodes endpoint) or the 0G docs.",
            args.indexer
                .clone()
                .unwrap_or_else(|| args.network.default_indexer().to_string())
        );
    }

    let rpc = args.rpc.clone().unwrap_or_else(|| args.network.default_rpc().to_string());
    let indexer = args
        .indexer
        .clone()
        .unwrap_or_else(|| args.network.default_indexer().to_string());

    println!("proofs issue #3 spike — Pack Commit latency");
    println!("network : {:?}", args.network);
    println!("rpc     : {rpc}");
    println!("indexer : {indexer} (reference only; node selection uses --node)");
    println!("nodes   : {:?}", args.node);
    println!("pack    : {} MiB", args.pack_mib);

    // SDK global config: 5 RPC retries, 5 s apart, 30 s timeout (SDK defaults).
    init_global_config(
        None,
        None,
        false,
        5,
        Duration::from_secs(5),
        Duration::from_secs(30),
    )
    .await
    .context("init_global_config")?;

    let web3 = must_new_web3(&rpc, &args.key).await;
    let clients = must_new_zgs_clients(&args.node).await;
    if clients.is_empty() {
        anyhow::bail!("no usable storage-node clients from --node");
    }
    let uploader = Uploader::new(web3.clone(), clients)
        .await
        .context("construct Uploader (checks chain id vs storage node)")?;

    // --- Fee + gas facts, checked against SPEC §7 ---
    // price_per_sector is the live on-chain Market price (A0GI per 256-byte sector).
    let price_per_sector = uploader
        .market
        .price_per_sector()
        .call()
        .await
        .context("read Market.pricePerSector")?;
    println!("\nMarket.pricePerSector = {price_per_sector} (A0GI per 256-byte sector)");

    let pack_bytes = args.pack_mib * 1024 * 1024;

    // ---------- Single-Pack Commit ----------
    println!("\n################ single Pack Commit ################");
    let single = commit_one_pack(&uploader, &web3, pack_bytes, args.task_size, price_per_sector)
        .await
        .context("single Pack Commit")?;
    single.timings.report(&format!("single Pack ({} MiB)", args.pack_mib));
    report_cost("single Pack", &single);

    // ---------- two Packs: one batchSubmit vs two single submits ----------
    // The issue asks to compare "two Packs in one batchSubmit" against the same two
    // Packs submitted separately, so we measure both — an apples-to-apples two-vs-two.
    if !args.no_batch {
        println!("\n################ batchSubmit of two Packs ################");
        let batch = commit_two_packs_batched(
            &uploader,
            &web3,
            pack_bytes,
            args.task_size,
            price_per_sector,
        )
        .await
        .context("batchSubmit of two Packs")?;
        batch.timings.report(&format!("batchSubmit, two {} MiB Packs", args.pack_mib));
        report_cost("batchSubmit (two Packs)", &batch);

        println!("\n################ two single submits (baseline) ################");
        let single_a = commit_one_pack(&uploader, &web3, pack_bytes, args.task_size, price_per_sector)
            .await
            .context("baseline single Pack A")?;
        let single_b = commit_one_pack(&uploader, &web3, pack_bytes, args.task_size, price_per_sector)
            .await
            .context("baseline single Pack B")?;
        let two_singles_submit =
            single_a.timings.submit_tx + single_b.timings.submit_tx;
        let two_singles_gas = single_a.gas_used + single_b.gas_used;

        println!("\n=== two Packs: batchSubmit vs two single submits ===");
        println!(
            "   submit tx step: batch {:.3} s  vs  two singles {:.3} s",
            batch.timings.submit_tx.as_secs_f64(),
            two_singles_submit.as_secs_f64()
        );
        println!(
            "   gas used:       batch {}  vs  two singles {}",
            batch.gas_used, two_singles_gas
        );
        println!(
            "   receipt waits:  batch 1  vs  two singles 2 (SPEC §7: ~95k extra gas per batched file)"
        );
    }

    println!("\nDone. Paste these numbers into the issue #3 comment; see FINDINGS.md for retention.");
    Ok(())
}

/// What one Commit cost, for reporting.
struct CommitResult {
    timings: StepTimings,
    /// A separately-measured estimate of the Merkle rebuild the SDK's upload() does
    /// inside step 5, so the report can show a transfer-only figure. Summed across
    /// Packs for the batch case.
    upload_overhead: Duration,
    gas_used: U256,
    effective_gas_price: U256,
    storage_fee: U256,
    pack_count: usize,
}

fn report_cost(label: &str, r: &CommitResult) {
    let transfer_only = r
        .timings
        .upload_segments
        .checked_sub(r.upload_overhead)
        .unwrap_or_default();
    println!(
        "   step 5 transfer-only estimate (upload \u{2212} Merkle rebuild): {:.3} s",
        transfer_only.as_secs_f64()
    );
    let gas_cost = r.gas_used * r.effective_gas_price; // wei (A0GI's base unit)
    println!("   --- {label} cost ---");
    println!("   gas used            : {}", r.gas_used);
    println!("   effective gas price : {} wei", r.effective_gas_price);
    println!("   gas cost            : {} wei  (~{} 0G)", gas_cost, format_0g(gas_cost));
    println!("   storage fee paid    : {} wei  (~{} 0G)", r.storage_fee, format_0g(r.storage_fee));
    if r.pack_count > 1 {
        println!("   (above covers {} Packs in one transaction)", r.pack_count);
    }
    println!("   SPEC §7 says: ~0.002 0G gas/submission, ~0.129 0G storage fee/GiB.");
}

/// Format a wei (1e18) amount as a short 0G figure.
fn format_0g(wei: U256) -> String {
    // Keep it simple: whole 0G plus 6 fractional digits.
    let whole = wei / U256::exp10(18);
    let frac = (wei % U256::exp10(18)) / U256::exp10(12); // micro-0G
    format!("{}.{:06}", whole, frac.as_u64())
}

/// Commit a single Pack, timing each SPEC §5.5 step separately.
async fn commit_one_pack(
    uploader: &Uploader,
    web3: &zg_storage_client::transfer::uploader::Web3Client,
    pack_bytes: usize,
    task_size: u64,
    price_per_sector: U256,
) -> Result<CommitResult> {
    use ethers::providers::Middleware;

    let data: Arc<dyn IterableData> = random_pack(pack_bytes);
    let tag = drive_id_tag();
    let mut t = StepTimings::default();

    // Step 1: build the Pack and compute its Merkle root locally.
    let start = Instant::now();
    let tree = Arc::new(merkle_tree(data.clone()).await.context("merkle_tree")?);
    let root = tree.root();
    t.build_pack = start.elapsed();

    // Build the submission (the Flow nodes + fee) locally; this is part of "build".
    let submission: Submission = Flow::new(data.clone(), tag.clone())
        .create_submission(uploader.flow.account)
        .await
        .context("create_submission")?;
    let storage_fee = submission.fee(&price_per_sector);

    // Step 2: submit the Flow transaction.
    let start = Instant::now();
    let opts = uploader.flow.create_transact_opts().await;
    let tx_hash = uploader
        .flow
        .submit(submission, storage_fee, opts)
        .await
        .context("Flow.submit")?;
    t.submit_tx = start.elapsed();

    // Step 3: wait for the receipt.
    let start = Instant::now();
    let receipt: TransactionReceipt = uploader
        .flow
        .wait_for_receipt(tx_hash, true, &RetryOption::default())
        .await
        .context("wait_for_receipt")?;
    t.wait_receipt = start.elapsed();

    // Step 4: wait for the storage nodes to see the log entry (polls at 1 s).
    let start = Instant::now();
    uploader
        .wait_for_log_entry(root, FinalityRequirement::TransactionPacked, Some(receipt.clone()))
        .await
        .context("wait_for_log_entry (packed)")?;
    t.wait_log_entry = start.elapsed();

    // Step 5: upload the segments. The log entry now exists, so upload() with
    // skip_tx=true uploads segments only (no second tx) and does not wait for
    // finalization (TransactionPacked), isolating the upload cost.
    //
    // Caveat: the SDK's upload() rebuilds the full-Pack Merkle tree and makes one
    // log-existence RPC before any bytes move. Both land inside this timer because
    // upload_file() (which does the pure transfer) is private. We pre-measure that
    // overhead (a second local merkle_tree build) so the report can subtract it and
    // show a transfer-only figure — the number FINDINGS cares about most.
    let overhead_start = Instant::now();
    let _ = merkle_tree(data.clone()).await.context("overhead merkle_tree")?;
    let upload_overhead = overhead_start.elapsed();

    let start = Instant::now();
    let opt = UploadOption {
        tags: tag.clone(),
        finality_required: FinalityRequirement::TransactionPacked,
        task_size,
        expected_replica: 1,
        skip_tx: true,
        fee: U256::zero(),
        nonce: U256::zero(),
    };
    uploader.upload(data.clone(), &opt).await.context("upload segments")?;
    t.upload_segments = start.elapsed();

    // Step 6: wait until the Pack is finalized.
    let start = Instant::now();
    uploader
        .wait_for_log_entry(root, FinalityRequirement::FileFinalized, None)
        .await
        .context("wait_for_log_entry (finalized)")?;
    t.wait_finalized = start.elapsed();

    // Prefer the receipt's actual effective gas price; fall back to the current gas
    // price if the node omitted it (legacy txs on some chains don't report it).
    let effective_gas_price = match receipt.effective_gas_price {
        Some(p) => p,
        None => web3.get_gas_price().await.unwrap_or_default(),
    };

    Ok(CommitResult {
        timings: t,
        upload_overhead,
        gas_used: receipt.gas_used.unwrap_or_default(),
        effective_gas_price,
        storage_fee,
        pack_count: 1,
    })
}

/// Commit two Packs in one `batchSubmit`, timing each step. This mirrors a Commit
/// that needs more than one Pack (SPEC §5.2), which the design submits together.
async fn commit_two_packs_batched(
    uploader: &Uploader,
    web3: &zg_storage_client::transfer::uploader::Web3Client,
    pack_bytes: usize,
    task_size: u64,
    price_per_sector: U256,
) -> Result<CommitResult> {
    use ethers::providers::Middleware;

    let packs: Vec<Arc<dyn IterableData>> = vec![random_pack(pack_bytes), random_pack(pack_bytes)];
    let tag = drive_id_tag();
    let mut t = StepTimings::default();

    // Step 1: build both Packs and their roots.
    let start = Instant::now();
    let mut trees = Vec::new();
    let mut submissions = Vec::new();
    for p in &packs {
        let tree = Arc::new(merkle_tree(p.clone()).await.context("merkle_tree")?);
        trees.push(tree);
        let submission = Flow::new(p.clone(), tag.clone())
            .create_submission(uploader.flow.account)
            .await
            .context("create_submission")?;
        submissions.push(submission);
    }
    t.build_pack = start.elapsed();

    let total_fee = submissions
        .iter()
        .map(|s| s.fee(&price_per_sector))
        .fold(U256::zero(), |a, f| a + f);

    // Step 2: one batchSubmit for both Packs.
    let start = Instant::now();
    let opts = uploader.flow.create_transact_opts().await;
    let tx_hash = uploader
        .flow
        .batch_submit(submissions, total_fee, opts)
        .await
        .context("Flow.batch_submit")?;
    t.submit_tx = start.elapsed();

    // Step 3: wait for the receipt.
    let start = Instant::now();
    let receipt = uploader
        .flow
        .wait_for_receipt(tx_hash, true, &RetryOption::default())
        .await
        .context("wait_for_receipt")?;
    t.wait_receipt = start.elapsed();

    // Step 4: wait for both log entries (slowest wins; check the last root).
    let start = Instant::now();
    for tree in &trees {
        uploader
            .wait_for_log_entry(
                tree.root(),
                FinalityRequirement::TransactionPacked,
                Some(receipt.clone()),
            )
            .await
            .context("wait_for_log_entry (packed)")?;
    }
    t.wait_log_entry = start.elapsed();

    // Step 5: upload segments for both Packs (skip_tx, packed-only). Pre-measure the
    // per-Pack Merkle-rebuild overhead the SDK's upload() does internally (see the
    // single-Pack path for why).
    let overhead_start = Instant::now();
    for p in &packs {
        let _ = merkle_tree(p.clone()).await.context("overhead merkle_tree")?;
    }
    let upload_overhead = overhead_start.elapsed();

    let start = Instant::now();
    for p in &packs {
        let opt = UploadOption {
            tags: tag.clone(),
            finality_required: FinalityRequirement::TransactionPacked,
            task_size,
            expected_replica: 1,
            skip_tx: true,
            fee: U256::zero(),
            nonce: U256::zero(),
        };
        uploader.upload(p.clone(), &opt).await.context("upload segments")?;
    }
    t.upload_segments = start.elapsed();

    // Step 6: wait until both Packs are finalized.
    let start = Instant::now();
    for tree in &trees {
        uploader
            .wait_for_log_entry(tree.root(), FinalityRequirement::FileFinalized, None)
            .await
            .context("wait_for_log_entry (finalized)")?;
    }
    t.wait_finalized = start.elapsed();

    let effective_gas_price = match receipt.effective_gas_price {
        Some(p) => p,
        None => web3.get_gas_price().await.unwrap_or_default(),
    };

    Ok(CommitResult {
        timings: t,
        upload_overhead,
        gas_used: receipt.gas_used.unwrap_or_default(),
        effective_gas_price,
        storage_fee: total_fee,
        pack_count: 2,
    })
}
