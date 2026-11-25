/**
 * The bodies of the account and Workspace routes (SPEC §4.2, §5.1, ADR-0016).
 *
 * An account's X25519 public key, derived from its Master Key on the user's Mac:
 *
 * ```json
 * { "publicKey": "0x<32 bytes>" }
 * ```
 *
 * A personal Workspace is set up with its Workspace Key wrapped under the account's Master Key.
 * The Coordinator can't open it and never tries:
 *
 * ```json
 * { "wrappedKey": "0x<72 to 512 bytes>" }
 * ```
 *
 * A device that opens one of the account's Drives names itself in the path by a random device
 * ID: 16 bytes of 0x-prefixed hex.
 */

import type { Hex } from "viem";

import { badRequest, isBytes32, isHexBytes, isObject, parseWrappedKey } from "./validate.ts";

/**
 * A Workspace ID: the account's Clerk user ID for a personal Workspace, and a Clerk
 * Organization ID for a shared one. Clerk's IDs are a prefix, `_` and base62.
 */
const WORKSPACE_ID = /^[A-Za-z0-9_]{1,64}$/;

export type SetPublicKeyRequest = { publicKey: Hex };

export type CreatePersonalWorkspaceRequest = { wrappedKey: Hex };

/**
 * Validates a Workspace ID from a path or a body.
 *
 * @throws {CoordinatorError} 400 if it can't be a Clerk user or Organization ID.
 */
export function parseWorkspaceId(value: unknown): string {
  if (typeof value !== "string" || !WORKSPACE_ID.test(value)) {
    throw badRequest("workspaceId must be a Clerk user or Organization ID");
  }
  return value;
}

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseSetPublicKey(body: unknown): SetPublicKeyRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  if (!isBytes32(body.publicKey)) {
    throw badRequest("publicKey must be 32 bytes of 0x-prefixed hex");
  }
  return { publicKey: body.publicKey.toLowerCase() as Hex };
}

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseCreatePersonalWorkspace(body: unknown): CreatePersonalWorkspaceRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  return { wrappedKey: parseWrappedKey(body.wrappedKey) };
}

/**
 * Validates a random device ID from a path, and returns it in lowercase.
 *
 * @throws {CoordinatorError} 400 if it is not 16 bytes of 0x-prefixed hex.
 */
export function parseDeviceId(value: unknown): Hex {
  if (!isHexBytes(value, 16, 16)) {
    throw badRequest("deviceId must be 16 bytes of 0x-prefixed hex");
  }
  return value.toLowerCase() as Hex;
}
