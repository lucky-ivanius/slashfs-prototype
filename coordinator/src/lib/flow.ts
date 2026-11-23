/**
 * The parts of 0G's Flow and Market contracts the Coordinator uses: building a Commit's
 * `batchSubmit` call and reading the `Submit` events back from its receipt (SPEC §4.2, §7).
 */

import {
  type Address,
  type Hex,
  type Log,
  decodeEventLog,
  encodeFunctionData,
  isAddressEqual,
  parseAbi,
} from "viem";

import type { CommitRequest } from "./commit-request.ts";

export const flowAbi = parseAbi([
  "struct SubmissionNode { bytes32 root; uint256 height; }",
  "struct SubmissionData { uint256 length; bytes tags; SubmissionNode[] nodes; }",
  "struct Submission { SubmissionData data; address submitter; }",
  "function batchSubmit(Submission[] submissions) payable returns (uint256[] indexes, bytes32[] digests, uint256[] startIndexes, uint256[] lengths)",
  "function market() view returns (address)",
  "event Submit(address indexed sender, bytes32 indexed identity, uint256 submissionIndex, uint256 startPos, uint256 length, SubmissionData submission)",
]);

export const marketAbi = parseAbi(["function pricePerSector() view returns (uint256)"]);

/**
 * The calldata for one Commit: every Pack in one `batchSubmit` (ADR-0004). The Coordinator sets
 * `tags` to the Drive ID and `submitter` to the sponsor wallet; the client sets neither.
 */
export function batchSubmitCalldata(request: CommitRequest, sponsor: Address): Hex {
  return encodeFunctionData({
    abi: flowAbi,
    functionName: "batchSubmit",
    args: [
      request.packs.map((pack) => ({
        data: {
          length: pack.length,
          tags: request.driveId,
          nodes: pack.nodes.map((node) => ({ root: node.root, height: BigInt(node.height) })),
        },
        submitter: sponsor,
      })),
    ],
  });
}

/**
 * Reads each Pack's sequence number from a Commit's receipt logs, in submission order.
 *
 * Only `Submit` events from the Flow contract and the sponsor wallet count. Each must carry
 * the Drive ID and the nodes the client sent, in order, so a sequence number is never handed
 * back for someone else's Pack.
 *
 * @throws {Error} if the events do not line up one-to-one with the request's Packs.
 */
export function submissionIndexes(
  logs: readonly Log[],
  flow: Address,
  sponsor: Address,
  request: CommitRequest,
): bigint[] {
  const events = logs.flatMap((log) => {
    if (!isAddressEqual(log.address, flow)) {
      return [];
    }
    try {
      const event = decodeEventLog({ abi: flowAbi, eventName: "Submit", ...log });
      return isAddressEqual(event.args.sender, sponsor) ? [event.args] : [];
    } catch {
      return [];
    }
  });
  if (events.length !== request.packs.length) {
    throw new Error(
      `the transaction has ${events.length} Submit events for ${request.packs.length} Packs`,
    );
  }
  return events.map((event, i) => {
    const pack = request.packs[i]!;
    const nodes = event.submission.nodes;
    const matches =
      event.submission.tags.toLowerCase() === request.driveId &&
      event.submission.length === pack.length &&
      nodes.length === pack.nodes.length &&
      nodes.every(
        (node, j) =>
          node.root.toLowerCase() === pack.nodes[j]!.root &&
          node.height === BigInt(pack.nodes[j]!.height),
      );
    if (!matches) {
      throw new Error(`Submit event ${i} does not describe Pack ${i} of the request`);
    }
    return event.submissionIndex;
  });
}
