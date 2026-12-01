import {
  type Address,
  type Hex,
  type PublicClient,
  type TransactionReceipt,
  TransactionReceiptNotFoundError,
} from "viem";

import { flowAddress, publicClient, sponsorAccount } from "../lib/chain.ts";
import { type CommitRequest, chargedBytes, packSectors } from "../lib/commit-request.ts";
import { CoordinatorError, errorMessage } from "../lib/errors.ts";
import { batchSubmitCalldata, flowAbi, marketAbi, submissionIndexes } from "../lib/flow.ts";
import type { Caller } from "../types.ts";
import { getDrive, readOnly } from "./drives.ts";

const GAS_BUFFER_PERCENT = 120n;

const RECEIPT_POLL_MS = 500;

const RECEIPT_TIMEOUT_MS = 60_000;

export type CommitResult = {
  txHash: Hex;
  txSeqs: number[];
  usedBytes: number;
};

const markets = new Map<Address, Promise<Address>>();

/**
 * Counts the bytes, sends every Pack in one `batchSubmit` and waits for the receipt. The count is
 * taken back only if 0G refuses the transaction or it reverts
 */
export async function submitCommit(
  env: CloudflareBindings,
  caller: Caller,
  request: CommitRequest,
): Promise<CommitResult> {
  const drive = await getDrive(env, caller, request.driveId);
  if ("access" in drive && drive.access !== "read_write") {
    throw readOnly();
  }

  const account = caller.kind === "agent" ? caller.workspaceId : caller.userId;
  const bytes = chargedBytes(request);
  const usage = env.USER_USAGE.getByName(account);
  const usedBytes = await usage.add(bytes);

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
    hash = result.hash;
  } catch (error) {
    await usage.remove(bytes);
    throw submissionFailed("0G did not accept the Commit", error);
  }

  let receipt: TransactionReceipt;
  try {
    receipt = await waitForReceipt(client, hash);
  } catch (error) {
    await wallet.forgetNonce();
    throw error;
  }
  if (receipt.status !== "success") {
    await usage.remove(bytes);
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
    usedBytes: Number(usedBytes),
  };
}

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
