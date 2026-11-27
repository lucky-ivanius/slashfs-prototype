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
 *
 * A shared Workspace is made with the name of its Clerk Organization, then set up with its
 * Workspace Key sealed with HPKE to the Admin's own public key:
 *
 * ```json
 * { "name": "Acme" }
 * { "sealedKey": "0x<80 to 512 bytes>" }
 * ```
 *
 * An Admin invites an email address to a shared Workspace (ADR-0022). Once its account
 * accepts, an Admin's app seals the Workspace Key to that account's public key, for the
 * Workspace Key's generation:
 *
 * ```json
 * { "email": "bob@example.com" }
 * { "generation": 1, "sealedKey": "0x<80 to 512 bytes>" }
 * ```
 *
 * Once a Member is removed, a remaining Member's app makes the next generation of the
 * Workspace Key: the current one encrypted under the new one, and the new one sealed to each
 * Member left (ADR-0017):
 *
 * ```json
 * { "generation": 2, "previousKey": "0x<72 bytes>",
 *   "members": [{ "userId": "user_…", "sealedKey": "0x<80 to 512 bytes>" }] }
 * ```
 */

import type { Hex } from "viem";

import type { NewWorkspaceGeneration } from "../durable-objects/workspace-state.ts";

import { parseSealedKey } from "./agent-request.ts";
import {
  badRequest,
  isBytes32,
  isHexBytes,
  isObject,
  isPlainName,
  parseWrappedKey,
} from "./validate.ts";

/**
 * A Workspace ID: the account's Clerk user ID for a personal Workspace, and a Clerk
 * Organization ID for a shared one. Clerk's IDs are a prefix, `_` and base62.
 */
const WORKSPACE_ID = /^[A-Za-z0-9_]{1,64}$/;

export type SetPublicKeyRequest = { publicKey: Hex };

export type CreatePersonalWorkspaceRequest = { wrappedKey: Hex };

export type CreateSharedWorkspaceRequest = { name: string };

export type SetUpSharedWorkspaceRequest = { sealedKey: Hex };

export type InviteRequest = { email: string };

export type SealForMemberRequest = { generation: number; sealedKey: Hex };

/** The longest Workspace name, in characters. */
export const MAX_WORKSPACE_NAME_CHARS = 64;

/** The longest email address, in characters (RFC 5321's limit on a path). */
const MAX_EMAIL_CHARS = 254;

/** A Clerk user ID: `user_` and base62. */
const USER_ID = /^user_[A-Za-z0-9]{1,59}$/;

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

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseCreateSharedWorkspace(body: unknown): CreateSharedWorkspaceRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  if (!isPlainName(body.name, MAX_WORKSPACE_NAME_CHARS)) {
    throw badRequest(
      `name must be 1 to ${MAX_WORKSPACE_NAME_CHARS} characters, with no control characters ` +
        "and no space at either end",
    );
  }
  return { name: body.name };
}

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseSetUpSharedWorkspace(body: unknown): SetUpSharedWorkspaceRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  return { sealedKey: parseSealedKey(body.sealedKey) };
}

/**
 * Reads the email address an Admin invites, trimmed and in lowercase, as Clerk keeps them.
 *
 * @throws {CoordinatorError} 400 if it can't be an email address.
 */
export function parseInvite(body: unknown): InviteRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const email = typeof body.email === "string" ? body.email.trim().toLowerCase() : "";
  const [local, domain, ...rest] = email.split("@");
  if (
    email.length > MAX_EMAIL_CHARS ||
    rest.length > 0 ||
    !local ||
    !domain ||
    // oxlint-disable-next-line no-control-regex -- control characters are what it looks for.
    /[\s\u0000-\u001f\u007f]/.test(email)
  ) {
    throw badRequest("email must be an email address");
  }
  return { email };
}

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseSealForMember(body: unknown): SealForMemberRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const { generation } = body;
  if (!Number.isSafeInteger(generation) || (generation as number) < 1) {
    throw badRequest("generation must be the generation of the Workspace's Workspace Key, from 1");
  }
  return { generation: generation as number, sealedKey: parseSealedKey(body.sealedKey) };
}

/**
 * Validates a Clerk user ID from a path.
 *
 * @throws {CoordinatorError} 400 if it can't be one.
 */
export function parseUserId(value: unknown): string {
  if (typeof value !== "string" || !USER_ID.test(value)) {
    throw badRequest("userId must be a Clerk user ID");
  }
  return value;
}

/**
 * The size of a previous Workspace Key: a 24-byte nonce, the 32-byte Workspace Key and a
 * 16-byte tag.
 */
const PREVIOUS_KEY_BYTES = 72;

/** The most Members a new Workspace Key may be sealed to. Clerk's free plan allows 20. */
export const MAX_MEMBERS_PER_GENERATION = 1000;

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseNewWorkspaceGeneration(body: unknown): NewWorkspaceGeneration {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const { generation, previousKey, members } = body;
  if (!Number.isSafeInteger(generation) || (generation as number) < 2) {
    throw badRequest("generation must be the Workspace Key's new generation, from 2");
  }
  if (!isHexBytes(previousKey, PREVIOUS_KEY_BYTES, PREVIOUS_KEY_BYTES)) {
    throw badRequest(`previousKey must be ${PREVIOUS_KEY_BYTES} bytes of 0x-prefixed hex`);
  }
  if (!Array.isArray(members) || members.length > MAX_MEMBERS_PER_GENERATION) {
    throw badRequest(`members must list up to ${MAX_MEMBERS_PER_GENERATION} Members`);
  }
  const sealed = members.map((member: unknown) => {
    if (!isObject(member)) {
      throw badRequest("each of members must be an object with userId and sealedKey");
    }
    return { userId: parseUserId(member.userId), sealedKey: parseSealedKey(member.sealedKey) };
  });
  if (new Set(sealed.map((m) => m.userId)).size !== sealed.length) {
    throw badRequest("members must name each Member once");
  }
  return {
    generation: generation as number,
    previousKey: previousKey.toLowerCase() as Hex,
    members: sealed,
  };
}
