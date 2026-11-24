/**
 * The bodies of the Drive routes (SPEC §4.2, §5.1).
 *
 * A Drive is created in a Workspace with its ID and its Drive Key wrapped under the
 * Workspace Key, for the Workspace's current Drive Key Generation (ADR-0016):
 *
 * ```json
 * { "workspaceId": "user_…", "driveId": "0x<32 bytes>", "generation": 1,
 *   "wrappedKey": "0x<72 to 512 bytes>" }
 * ```
 *
 * The Coordinator can't open `wrappedKey` and never tries. Several writers may Commit to one
 * Drive (ADR-0014), and its Head moves only by compare-and-swap: the Client names the Head
 * its Commit started from (`null` before the first Commit) and the Head to move to.
 *
 * ```json
 * { "expected": { "txSeq": 41, "offset": 0, "length": 120 }, "head": { "txSeq": 42, ... } }
 * ```
 */

import type { Hex } from "viem";

import { badRequest, isBytes32, isObject, parseWrappedKey } from "./validate.ts";
import { parseWorkspaceId } from "./workspace-request.ts";

/** Where a Drive's root folder node lives: a Pack's sequence number, offset and length. */
export type Head = { txSeq: number; offset: number; length: number };

export type CreateDriveRequest = {
  workspaceId: string;
  driveId: Hex;
  /** The Drive Key Generation the key was wrapped for, from 1. */
  generation: number;
  wrappedKey: Hex;
};

export type MoveHeadRequest = { expected: Head | null; head: Head };

/**
 * Validates a Drive ID from a path or a body, and returns it in lowercase.
 *
 * @throws {CoordinatorError} 400 if it is not 32 bytes of hex.
 */
export function parseDriveId(value: unknown): Hex {
  if (!isBytes32(value)) {
    throw badRequest("driveId must be 32 bytes of 0x-prefixed hex");
  }
  return value.toLowerCase() as Hex;
}

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseCreateDrive(body: unknown): CreateDriveRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const workspaceId = parseWorkspaceId(body.workspaceId);
  const driveId = parseDriveId(body.driveId);
  const { generation, wrappedKey } = body;
  if (!isCount(generation) || generation === 0) {
    throw badRequest("generation must be the Drive Key Generation, from 1");
  }
  return { workspaceId, driveId, generation, wrappedKey: parseWrappedKey(wrappedKey) };
}

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseMoveHead(body: unknown): MoveHeadRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  if (!("expected" in body)) {
    throw badRequest("expected must be the Head the Commit started from, or null");
  }
  return {
    expected: body.expected === null ? null : parseHead(body.expected, "expected"),
    head: parseHead(body.head, "head"),
  };
}

function parseHead(value: unknown, field: string): Head {
  if (!isObject(value)) {
    throw badRequest(`${field} must be an object with txSeq, offset and length`);
  }
  const { txSeq, offset, length } = value;
  if (!isCount(txSeq) || !isCount(offset) || !isCount(length) || length === 0) {
    throw badRequest(
      `${field} must have a txSeq and offset of 0 or more, and a length of 1 or more`,
    );
  }
  return { txSeq, offset, length };
}

function isCount(value: unknown): value is number {
  return Number.isSafeInteger(value) && (value as number) >= 0;
}

export function sameHead(a: Head | null, b: Head | null): boolean {
  if (a === null || b === null) {
    return a === b;
  }
  return a.txSeq === b.txSeq && a.offset === b.offset && a.length === b.length;
}
