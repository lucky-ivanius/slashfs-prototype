/**
 * Pays for one Commit (SPEC §4.2, §5.5 step 3): check the user owns the Drive, charge their
 * quota, send every Pack in one `batchSubmit` from the sponsor wallet, and read each Pack's
 * sequence number from the receipt. Moving the Head is a separate call, once the Packs are
 * finalized.
 *
 * The quota is charged before anything is sent and refunded if the node refuses the
 * transaction or it reverts. A transaction whose send reply was lost, or that was not seen
 * in time, keeps its charge, because it may still land.
 */

import {
  type Address,
  type Hex,
  type PublicClient,
  type TransactionReceipt,
  TransactionReceiptNotFoundError,
} from "viem";

import { QUOTA_BYTES } from "../durable-objects/user-quota.ts";
import { flowAddress, publicClient, sponsorAccount } from "../lib/chain.ts";
import { type CommitRequest, chargedBytes, packSectors } from "../lib/commit-request.ts";
import { CoordinatorError, errorMessage } from "../lib/errors.ts";
import { batchSubmitCalldata, flowAbi, marketAbi, submissionIndexes } from "../lib/flow.ts";
import { getDrive } from "./drives.ts";

/** Gas headroom over the node's estimate, in percent (the 0G SDKs use the same). */
const GAS_BUFFER_PERCENT = 120n;

/** How often to ask for the receipt. 0G makes a block about every 0.84 s (SPEC §7). */
const RECEIPT_POLL_MS = 500;

/** How long to wait for the receipt before giving the client the hash and an error. */
const RECEIPT_TIMEOUT_MS = 60_000;

/** The response to a landed Commit. */
export type CommitResult = {
  /** The Commit's Flow transaction. */
  txHash: Hex;
  /** Each Pack's sequence number, in request order. They are consecutive (ADR-0006). */
  txSeqs: number[];
  /** The user's uploaded bytes after this Commit. */
  usedBytes: number;
  /** The user's quota. */
  quotaBytes: number;
};

const markets = new Map<Address, Promise<Address>>();

export async function submitCommit(
  env: CloudflareBindings,
  userId: string,
  request: CommitRequest,
): Promise<CommitResult> {
  // Only a Drive's owner may add to it, so nobody else's Packs carry its tag.
  await getDrive(env, userId, request.driveId);

  const bytes = chargedBytes(request);
  const quota = env.USER_QUOTA.getByName(userId);
  const charge = await quota.charge(bytes);
  if (!charge.ok) {
    throw new CoordinatorError(
      403,
      "quota_exceeded",
      `this Commit needs ${formatBytes(bytes)}, but only ${formatBytes(QUOTA_BYTES - charge.usedBytes)} ` +
        `of your ${formatBytes(QUOTA_BYTES)} quota is left`,
      quotaDetails(charge.usedBytes),
    );
  }

  const client = publicClient(env);
  const flow = flowAddress(env);
  const wallet = env.SPONSOR_WALLET.getByName("sponsor");
  let hash: Hex;
  try {
    const sponsor = sponsorAccount(env).address;
    const data = batchSubmitCalldata(request, sponsor);
    const price = await pricePerSector(client, flow);
    const sectors = request.packs.reduce((sum, pack) => sum + packSectors(pack), 0n);
    const value = sectors * price;
    const [estimate, gasPrice] = await Promise.all([
      client.estimateGas({ account: sponsor, to: flow, data, value }),
      client.getGasPrice(),
    ]);
    const gas = (estimate * GAS_BUFFER_PERCENT) / 100n;
    const result = await wallet.send({ data, value, gas, gasPrice });
    if (result.outcome === "refused") {
      throw new Error(result.reason);
    }
    // A lost reply leaves the outcome to the chain: wait for the receipt as if it was sent.
    hash = result.hash;
  } catch (error) {
    await quota.refund(bytes);
    throw submissionFailed("0G did not accept the Commit", error);
  }

  let receipt: TransactionReceipt;
  try {
    receipt = await waitForReceipt(client, hash);
  } catch (error) {
    // If the transaction was dropped, later Commits must not queue behind its nonce.
    await wallet.forgetNonce();
    throw error;
  }
  if (receipt.status !== "success") {
    await quota.refund(bytes);
    throw new CoordinatorError(502, "reverted", `the Commit's transaction ${hash} reverted`, {
      txHash: hash,
    });
  }

  let indexes: bigint[];
  try {
    indexes = submissionIndexes(receipt.logs, flow, sponsorAccount(env).address, request);
  } catch (error) {
    throw submissionFailed(`the Commit's transaction ${hash} landed, but`, error, hash);
  }
  return {
    txHash: hash,
    txSeqs: indexes.map(Number),
    ...quotaDetails(charge.usedBytes),
  };
}

/** The Market contract's price per sector, with the Market's address cached per isolate. */
async function pricePerSector(client: PublicClient, flow: Address): Promise<bigint> {
  let market = markets.get(flow);
  if (market === undefined) {
    market = client.readContract({ address: flow, abi: flowAbi, functionName: "market" });
    markets.set(flow, market);
    market.catch(() => markets.delete(flow));
  }
  return client.readContract({
    address: await market,
    abi: marketAbi,
    functionName: "pricePerSector",
  });
}

async function waitForReceipt(client: PublicClient, hash: Hex): Promise<TransactionReceipt> {
  const deadline = Date.now() + RECEIPT_TIMEOUT_MS;
  for (;;) {
    try {
      return await client.getTransactionReceipt({ hash });
    } catch (error) {
      if (!(error instanceof TransactionReceiptNotFoundError)) {
        throw submissionFailed(`reading the receipt of ${hash} failed`, error, hash);
      }
    }
    if (Date.now() >= deadline) {
      throw new CoordinatorError(
        504,
        "not_confirmed",
        `the Commit's transaction ${hash} was sent but not confirmed within ${RECEIPT_TIMEOUT_MS / 1000} s`,
        { txHash: hash },
      );
    }
    await new Promise((resolve) => setTimeout(resolve, RECEIPT_POLL_MS));
  }
}

function submissionFailed(what: string, error: unknown, txHash?: Hex): CoordinatorError {
  if (error instanceof CoordinatorError) {
    return error;
  }
  console.error(what, error);
  return new CoordinatorError(
    502,
    "submission_failed",
    `${what}: ${errorMessage(error)}`,
    txHash ? { txHash } : {},
  );
}

function quotaDetails(usedBytes: bigint): { usedBytes: number; quotaBytes: number } {
  return { usedBytes: Number(usedBytes), quotaBytes: Number(QUOTA_BYTES) };
}

function formatBytes(bytes: bigint): string {
  const gib = Number(bytes) / 1024 ** 3;
  return gib >= 0.01 ? `${gib.toFixed(2)} GiB` : `${bytes} bytes`;
}
