/**
 * The body of `POST /v1/commits` (SPEC §4.2): the Drive ID and, for each Pack, its `length`
 * and the `nodes` of its 0G Merkle tree. The client computes `nodes` because the Relayer
 * never sees Pack bytes.
 *
 * ```json
 * {
 *   "driveId": "0x<32 bytes>",
 *   "packs": [{ "length": 1048576, "nodes": [{ "root": "0x<32 bytes>", "height": 12 }] }]
 * }
 * ```
 */

import { type Hex, isHex } from "viem";

import { RelayerError } from "./errors.ts";

/** Bytes per 0G sector, the unit the Flow contract charges for (SPEC §7). */
export const SECTOR_BYTES = 256n;

/**
 * The most Packs one Commit may carry. `batchSubmit` costs about 95k gas per extra file
 * against a 36M block gas limit (SPEC §7), so this leaves room to spare.
 */
export const MAX_PACKS_PER_COMMIT = 256;

/**
 * The tallest subtree a node may claim. 2^40 sectors is 256 TiB, far past any quota, so
 * this only keeps the arithmetic and the calldata sane.
 */
const MAX_NODE_HEIGHT = 40;

/** One subtree root of a Pack's 0G Merkle tree, covering 2^height sectors. */
export type SubmissionNode = { root: Hex; height: number };

/** What the client says about one Pack. */
export type PackSubmission = { length: bigint; nodes: SubmissionNode[] };

/** A validated Commit request. */
export type CommitRequest = { driveId: Hex; packs: PackSubmission[] };

/**
 * Validates a request body.
 *
 * It checks shape and bounds only. Whether `length` agrees with `nodes` is the Flow
 * contract's call, and the quota never relies on `length` (see {@link chargedBytes}).
 *
 * @throws {RelayerError} 400 naming the first problem found.
 */
export function parseCommitRequest(body: unknown): CommitRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const driveId = body.driveId;
  if (!isBytes32(driveId)) {
    throw badRequest("driveId must be 32 bytes of 0x-prefixed hex");
  }
  const packs = body.packs;
  if (!Array.isArray(packs) || packs.length === 0 || packs.length > MAX_PACKS_PER_COMMIT) {
    throw badRequest(`packs must list 1 to ${MAX_PACKS_PER_COMMIT} Packs`);
  }
  return {
    driveId: driveId.toLowerCase() as Hex,
    packs: packs.map((pack, i) => parsePack(pack, i)),
  };
}

function parsePack(pack: unknown, i: number): PackSubmission {
  if (!isObject(pack)) {
    throw badRequest(`packs[${i}] must be an object`);
  }
  const length = pack.length;
  if (!Number.isSafeInteger(length) || (length as number) < 1) {
    throw badRequest(`packs[${i}].length must be a positive integer`);
  }
  const nodes = pack.nodes;
  if (!Array.isArray(nodes) || nodes.length === 0 || nodes.length > MAX_NODE_HEIGHT + 1) {
    throw badRequest(`packs[${i}].nodes must list 1 to ${MAX_NODE_HEIGHT + 1} nodes`);
  }
  const parsed = nodes.map((node: unknown, j): SubmissionNode => {
    const where = `packs[${i}].nodes[${j}]`;
    if (!isObject(node) || !isBytes32(node.root)) {
      throw badRequest(`${where}.root must be 32 bytes of 0x-prefixed hex`);
    }
    const height = node.height;
    if (
      !Number.isInteger(height) ||
      (height as number) < 0 ||
      (height as number) > MAX_NODE_HEIGHT
    ) {
      throw badRequest(`${where}.height must be an integer from 0 to ${MAX_NODE_HEIGHT}`);
    }
    return { root: node.root.toLowerCase() as Hex, height: height as number };
  });
  // 0G splits a file into subtrees of strictly falling size (SPEC §7).
  for (let j = 1; j < parsed.length; j++) {
    if (parsed[j]!.height >= parsed[j - 1]!.height) {
      throw badRequest(`packs[${i}].nodes must have strictly decreasing heights`);
    }
  }
  return { length: BigInt(length as number), nodes: parsed };
}

/** The sectors the Flow contract charges for one Pack: 2^height per node. */
export function packSectors(pack: PackSubmission): bigint {
  return pack.nodes.reduce((sum, node) => sum + (1n << BigInt(node.height)), 0n);
}

/**
 * The bytes a Commit counts against the uploader's quota. It comes from the sectors in
 * `nodes`, which is what the Flow contract charges for, never from the client's `length`.
 */
export function chargedBytes(request: CommitRequest): bigint {
  return request.packs.reduce((sum, pack) => sum + packSectors(pack) * SECTOR_BYTES, 0n);
}

function badRequest(message: string): RelayerError {
  return new RelayerError(400, "bad_request", message);
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isBytes32(value: unknown): value is Hex {
  return typeof value === "string" && value.length === 66 && isHex(value, { strict: true });
}
