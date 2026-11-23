/**
 * The bodies of the Drive routes (SPEC §4.2, §5.1).
 *
 * A Drive is created with its ID and its Drive Key wrapped under the owner's Master Key:
 *
 * ```json
 * { "driveId": "0x<32 bytes>", "wrappedKey": "0x<72 to 512 bytes>" }
 * ```
 *
 * The Coordinator can't open `wrappedKey` and never tries. Its Head moves by compare-and-swap:
 * the client names the Head its Commit started from (`null` before the first Commit) and the
 * Head to move to. Only the device holding the Writer Lease may move it, so the client names
 * itself as `holder` too.
 *
 * ```json
 * { "holder": "0x<32 bytes>", "expected": { "txSeq": 41, "offset": 0, "length": 120 },
 *   "head": { "txSeq": 42, ... } }
 * ```
 *
 * A device claims or renews the Writer Lease (SPEC §5.6) with the random holder ID it made
 * for itself, and asks for a take-over with `takeOver`, which defaults to false:
 *
 * ```json
 * { "holder": "0x<32 bytes>", "takeOver": true }
 * ```
 */

import type { Hex } from "viem";

import { badRequest, isBytes32, isHexBytes, isObject } from "./validate.ts";

/**
 * The smallest wrapped Drive Key: a 24-byte nonce, the 32-byte key and a 16-byte tag. A
 * wrapped key also seals the Drive's name, so most are longer.
 */
export const WRAPPED_KEY_MIN_BYTES = 72;

/** Room for the key and a long Drive name, with plenty to spare. */
export const WRAPPED_KEY_MAX_BYTES = 512;

/** Where a Drive's root folder node lives: a Pack's sequence number, offset and length. */
export type Head = { txSeq: number; offset: number; length: number };

export type CreateDriveRequest = { driveId: Hex; wrappedKey: Hex };

/**
 * A Writer Lease holder ID: the random 32 bytes one mount names itself with, in lowercase
 * hex. Branded so it can't be passed where a Drive ID is expected, or the reverse.
 */
export type LeaseHolder = Hex & { readonly __brand: "LeaseHolder" };

export type MoveHeadRequest = { holder: LeaseHolder; expected: Head | null; head: Head };

export type ClaimLeaseRequest = { holder: LeaseHolder; takeOver: boolean };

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
  const driveId = parseDriveId(body.driveId);
  const wrappedKey = body.wrappedKey;
  if (!isHexBytes(wrappedKey, WRAPPED_KEY_MIN_BYTES, WRAPPED_KEY_MAX_BYTES)) {
    throw badRequest(
      `wrappedKey must be ${WRAPPED_KEY_MIN_BYTES} to ${WRAPPED_KEY_MAX_BYTES} bytes of 0x-prefixed hex`,
    );
  }
  return { driveId, wrappedKey: wrappedKey.toLowerCase() as Hex };
}

/**
 * Validates a Writer Lease holder ID from a path or a body, and returns it in lowercase.
 *
 * @throws {CoordinatorError} 400 if it is not 32 bytes of hex.
 */
export function parseHolder(value: unknown): LeaseHolder {
  const holder = typeof value === "string" ? value.toLowerCase() : value;
  if (!isLeaseHolder(holder)) {
    throw badRequest("holder must be 32 bytes of 0x-prefixed hex");
  }
  return holder;
}

function isLeaseHolder(value: unknown): value is LeaseHolder {
  return isBytes32(value) && value === value.toLowerCase();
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
    holder: parseHolder(body.holder),
    expected: body.expected === null ? null : parseHead(body.expected, "expected"),
    head: parseHead(body.head, "head"),
  };
}

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseClaimLease(body: unknown): ClaimLeaseRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const takeOver = body.takeOver ?? false;
  if (typeof takeOver !== "boolean") {
    throw badRequest("takeOver must be true or false");
  }
  return { holder: parseHolder(body.holder), takeOver };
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
