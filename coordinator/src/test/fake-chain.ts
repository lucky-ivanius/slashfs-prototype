/**
 * A fake 0G chain behind the EVM JSON-RPC endpoint, for tests. Install it in place of
 * `fetch`; it answers the calls the Coordinator makes and behaves like a node where it matters:
 *
 * - It recovers the signer of every raw transaction and enforces nonces strictly: a reused
 *   nonce fails with "nonce too low", and a gap fails too (a real node would queue it and
 *   it would never land, which a test could only see as a hang).
 * - It checks each `batchSubmit` pays exactly `pricePerSector` per sector in its `nodes`.
 * - It mines every accepted transaction at once, with one `Submit` event per submission
 *   and consecutive submission indexes, as the Flow contract does.
 */

import {
  type Address,
  type Hex,
  decodeFunctionData,
  encodeAbiParameters,
  encodeEventTopics,
  encodeFunctionResult,
  isAddressEqual,
  keccak256,
  numberToHex,
  parseAbiParameters,
  parseTransaction,
  recoverTransactionAddress,
  toFunctionSelector,
} from "viem";

import { flowAbi, marketAbi } from "../lib/flow.ts";

const MARKET: Address = "0x000000000000000000000000000000000000bEEF";
const ZERO_HASH: Hex = `0x${"00".repeat(32)}`;

/** The non-indexed fields of the Flow `Submit` event, which make up its log data. */
const SUBMIT_EVENT_DATA = parseAbiParameters(
  "uint256 submissionIndex, uint256 startPos, uint256 length, (uint256 length, bytes tags, (bytes32 root, uint256 height)[] nodes) submission",
);

/** One `batchSubmit` the fake chain accepted. */
export type SentCommit = {
  hash: Hex;
  from: Address;
  nonce: number;
  value: bigint;
  submissions: readonly {
    data: {
      length: bigint;
      tags: Hex;
      nodes: readonly { root: Hex; height: bigint }[];
    };
    submitter: Address;
  }[];
};

type RpcRequest = { id: number; method: string; params: unknown[] };

export class FakeChain {
  readonly rpcUrl: string;
  readonly chainId: number;
  readonly flow: Address;
  readonly pricePerSector = 1_000_000n;
  /** Accepted transactions, in the order they were mined. */
  readonly sent: SentCommit[] = [];
  /** Raw transactions the fake refused, with the error it gave. */
  readonly refused: string[] = [];
  /** The next `sendRawTransaction` fails with this message instead of being mined. */
  failNextSend: string | undefined;
  /** The next `sendRawTransaction` is mined, but its reply is lost on the way back. */
  loseNextSendReply = false;
  /** Mined transactions revert instead of succeeding. */
  revert = false;

  #nonces = new Map<string, number>();
  #nextSubmission = 4_000n;
  #receipts = new Map<Hex, Record<string, unknown>>();

  constructor(options: { rpcUrl: string; chainId: number; flow: Address }) {
    this.rpcUrl = options.rpcUrl;
    this.chainId = options.chainId;
    this.flow = options.flow;
  }

  /** Mines a transaction from `address` that the Coordinator didn't send, using up a nonce. */
  useNonceElsewhere(address: Address): void {
    const key = address.toLowerCase();
    this.#nonces.set(key, (this.#nonces.get(key) ?? 0) + 1);
  }

  /** A `fetch` that serves the RPC URL and refuses everything else. */
  readonly fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const request = new Request(input, init);
    if (request.url.replace(/\/$/, "") !== this.rpcUrl.replace(/\/$/, "")) {
      throw new Error(`the fake chain does not serve ${request.url}`);
    }
    const body = (await request.json()) as RpcRequest | RpcRequest[];
    const answer = Array.isArray(body)
      ? await Promise.all(body.map((r) => this.#answer(r)))
      : await this.#answer(body);
    if (
      !Array.isArray(body) &&
      body.method === "eth_sendRawTransaction" &&
      this.loseNextSendReply
    ) {
      this.loseNextSendReply = false;
      throw new TypeError("Network connection lost.");
    }
    return Response.json(answer);
  };

  async #answer(request: RpcRequest): Promise<Record<string, unknown>> {
    // A little jitter, so calls that are not serialized really do interleave.
    await new Promise((resolve) => setTimeout(resolve, Math.random() * 5));
    try {
      return { jsonrpc: "2.0", id: request.id, result: await this.#call(request) };
    } catch (error) {
      return {
        jsonrpc: "2.0",
        id: request.id,
        error: { code: -32000, message: error instanceof Error ? error.message : String(error) },
      };
    }
  }

  async #call({ method, params }: RpcRequest): Promise<unknown> {
    switch (method) {
      case "eth_chainId":
        return numberToHex(this.chainId);
      case "eth_blockNumber":
        return numberToHex(this.sent.length + 1);
      case "eth_gasPrice":
        return numberToHex(4_000_000_000n);
      case "eth_estimateGas":
        return numberToHex(200_000n);
      case "eth_getTransactionCount":
        return numberToHex(this.#nonces.get((params[0] as string).toLowerCase()) ?? 0);
      case "eth_call":
        return this.#ethCall(params[0] as { to: Address; data: Hex });
      case "eth_sendRawTransaction":
        return this.#send(params[0] as Hex);
      case "eth_getTransactionReceipt":
        return this.#receipts.get(params[0] as Hex) ?? null;
      default:
        throw new Error(`the fake chain does not implement ${method}`);
    }
  }

  #ethCall({ to, data }: { to: Address; data: Hex }): Hex {
    if (isAddressEqual(to, this.flow) && data === toFunctionSelector("market()")) {
      return encodeFunctionResult({ abi: flowAbi, functionName: "market", result: MARKET });
    }
    if (isAddressEqual(to, MARKET) && data === toFunctionSelector("pricePerSector()")) {
      return encodeFunctionResult({
        abi: marketAbi,
        functionName: "pricePerSector",
        result: this.pricePerSector,
      });
    }
    throw new Error(`the fake chain has no contract call ${data} at ${to}`);
  }

  async #send(raw: Hex): Promise<Hex> {
    const refuse = (message: string): never => {
      this.refused.push(message);
      throw new Error(message);
    };
    if (this.failNextSend !== undefined) {
      const message = this.failNextSend;
      this.failNextSend = undefined;
      refuse(message);
    }
    const tx = parseTransaction(raw);
    const from = await recoverTransactionAddress({ serializedTransaction: raw as never });
    const expected = this.#nonces.get(from.toLowerCase()) ?? 0;
    if (tx.chainId !== this.chainId) refuse(`wrong chain id ${tx.chainId}`);
    if (tx.to === undefined || tx.to === null || !isAddressEqual(tx.to, this.flow)) {
      refuse(`transaction is not to the Flow contract`);
    }
    if (tx.nonce! < expected) refuse(`nonce too low: next nonce ${expected}, tx nonce ${tx.nonce}`);
    if (tx.nonce! > expected) refuse(`nonce gap: next nonce ${expected}, tx nonce ${tx.nonce}`);

    const call = decodeFunctionData({ abi: flowAbi, data: tx.data! });
    if (call.functionName !== "batchSubmit") refuse(`unexpected call ${call.functionName}`);
    const submissions = (call.args as unknown as [SentCommit["submissions"]])[0];
    const sectors = submissions
      .flatMap((s) => s.data.nodes)
      .reduce((sum, node) => sum + (1n << node.height), 0n);
    if (tx.value !== sectors * this.pricePerSector) {
      refuse(`fee ${tx.value} does not pay for ${sectors} sectors`);
    }

    this.#nonces.set(from.toLowerCase(), expected + 1);
    const hash = keccak256(raw);
    this.sent.push({ hash, from, nonce: tx.nonce!, value: tx.value!, submissions });
    this.#receipts.set(hash, this.#receipt(hash, from, submissions));
    return hash;
  }

  #receipt(hash: Hex, from: Address, submissions: SentCommit["submissions"]) {
    const block = numberToHex(this.sent.length + 1);
    const logs = this.revert
      ? []
      : submissions.map((submission, i) => {
          const index = this.#nextSubmission++;
          return {
            address: this.flow,
            topics: encodeEventTopics({
              abi: flowAbi,
              eventName: "Submit",
              args: { sender: from, identity: keccak256(submission.data.nodes[0]!.root) },
            }),
            data: encodeAbiParameters(SUBMIT_EVENT_DATA, [
              index,
              index * 1024n,
              submission.data.length,
              submission.data,
            ]),
            blockNumber: block,
            blockHash: ZERO_HASH,
            transactionHash: hash,
            transactionIndex: "0x0",
            logIndex: numberToHex(i),
            removed: false,
          };
        });
    return {
      transactionHash: hash,
      transactionIndex: "0x0",
      blockHash: ZERO_HASH,
      blockNumber: block,
      from,
      to: this.flow,
      cumulativeGasUsed: "0x30d40",
      gasUsed: "0x30d40",
      effectiveGasPrice: numberToHex(4_000_000_000n),
      contractAddress: null,
      logs,
      logsBloom: `0x${"00".repeat(256)}`,
      status: this.revert ? "0x0" : "0x1",
      type: "0x0",
    };
  }
}
