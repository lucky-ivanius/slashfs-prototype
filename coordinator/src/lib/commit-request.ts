import type { Hex } from "viem";

import { parseDriveId } from "./drive-request.ts";
import { badRequest, isBytes32, isObject } from "./validate.ts";

export const SECTOR_BYTES = 256n;

export const MAX_PACKS_PER_COMMIT = 256;

const MAX_NODE_HEIGHT = 40;

export type SubmissionNode = { root: Hex; height: number };

export type PackSubmission = { length: bigint; nodes: SubmissionNode[] };

export type CommitRequest = { driveId: Hex; packs: PackSubmission[] };

/** Checks shape and bounds only. Whether `length` matches `nodes` is the Flow contract's call */
export function parseCommitRequest(body: unknown): CommitRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const driveId = parseDriveId(body.driveId);
  const packs = body.packs;
  if (!Array.isArray(packs) || packs.length === 0 || packs.length > MAX_PACKS_PER_COMMIT) {
    throw badRequest(`packs must list 1 to ${MAX_PACKS_PER_COMMIT} Packs`);
  }
  return {
    driveId,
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
  for (let j = 1; j < parsed.length; j++) {
    if (parsed[j]!.height >= parsed[j - 1]!.height) {
      throw badRequest(`packs[${i}].nodes must have strictly decreasing heights`);
    }
  }
  return { length: BigInt(length as number), nodes: parsed };
}

export function packSectors(pack: PackSubmission): bigint {
  return pack.nodes.reduce((sum, node) => sum + (1n << BigInt(node.height)), 0n);
}

/**
 * Counts from the sectors in `nodes`, which the Flow contract charges for, never from the
 * client's `length`
 */
export function chargedBytes(request: CommitRequest): bigint {
  return request.packs.reduce((sum, pack) => sum + packSectors(pack) * SECTOR_BYTES, 0n);
}
