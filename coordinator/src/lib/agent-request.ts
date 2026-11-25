/**
 * The bodies of the Agent routes (SPEC §4.2, §5.6, ADR-0018).
 *
 * An Admin creates an Agent with a name, the X25519 public key their Mac made for it, and,
 * for each chosen Drive of the Workspace, its access and its Drive Key sealed to that key
 * with HPKE, for the Drive's current Drive Key Generation:
 *
 * ```json
 * { "name": "CI sandbox", "publicKey": "0x<32 bytes>",
 *   "drives": [{ "driveId": "0x<32 bytes>", "access": "read_write", "generation": 1,
 *                "sealedKey": "0x<80 to 512 bytes>" }] }
 * ```
 *
 * The Coordinator can't open `sealedKey` and never tries. An Agent ID is 16 random bytes of
 * 0x-prefixed hex, which the Coordinator picks.
 */

import type { Hex } from "viem";

import { parseDriveId } from "./drive-request.ts";
import { badRequest, isBytes32, isHexBytes, isObject } from "./validate.ts";

/** What an Agent may do with one of its Drives. */
export type AgentAccess = "read_write" | "read_only";

/** One Drive an Agent is made for, with its Drive Key sealed to the Agent. */
export type AgentDriveGrant = {
  driveId: Hex;
  access: AgentAccess;
  /** The Drive Key Generation `sealedKey` holds, from 1. */
  generation: number;
  sealedKey: Hex;
};

export type CreateAgentRequest = {
  name: string;
  publicKey: Hex;
  drives: AgentDriveGrant[];
};

/** The longest Agent name, in characters. */
export const MAX_AGENT_NAME_CHARS = 64;

/** The most Drives one Agent may use: every Drive of a full Workspace. */
export const MAX_AGENT_DRIVES = 100;

/**
 * The smallest sealed key: HPKE's 32-byte encapsulated key, the 32-byte Drive Key and a
 * 16-byte tag. It also seals the Drive's name, so most are longer.
 */
const SEALED_KEY_MIN_BYTES = 80;

/** Room for a key and a long Drive name, with plenty to spare. */
const SEALED_KEY_MAX_BYTES = 512;

/**
 * Validates an Agent ID from a path, and returns it in lowercase.
 *
 * @throws {CoordinatorError} 400 if it is not 16 bytes of 0x-prefixed hex.
 */
export function parseAgentId(value: unknown): Hex {
  if (!isHexBytes(value, 16, 16)) {
    throw badRequest("agentId must be 16 bytes of 0x-prefixed hex");
  }
  return value.toLowerCase() as Hex;
}

/** @throws {CoordinatorError} 400 naming the first problem found. */
export function parseCreateAgent(body: unknown): CreateAgentRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const { name, publicKey, drives } = body;
  if (!isAgentName(name)) {
    throw badRequest(
      `name must be 1 to ${MAX_AGENT_NAME_CHARS} characters, with no control characters ` +
        "and no space at either end",
    );
  }
  if (!isBytes32(publicKey)) {
    throw badRequest("publicKey must be 32 bytes of 0x-prefixed hex");
  }
  if (!Array.isArray(drives) || drives.length === 0 || drives.length > MAX_AGENT_DRIVES) {
    throw badRequest(`drives must list 1 to ${MAX_AGENT_DRIVES} Drives`);
  }
  const grants = drives.map(parseGrant);
  if (new Set(grants.map((grant) => grant.driveId)).size !== grants.length) {
    throw badRequest("drives must name each Drive once");
  }
  return { name, publicKey: publicKey.toLowerCase() as Hex, drives: grants };
}

function parseGrant(value: unknown): AgentDriveGrant {
  if (!isObject(value)) {
    throw badRequest(
      "each of drives must be an object with driveId, access, generation and sealedKey",
    );
  }
  const driveId = parseDriveId(value.driveId);
  const { access, generation, sealedKey } = value;
  if (access !== "read_write" && access !== "read_only") {
    throw badRequest('access must be "read_write" or "read_only"');
  }
  if (!Number.isSafeInteger(generation) || (generation as number) < 1) {
    throw badRequest("generation must be the Drive Key Generation, from 1");
  }
  return {
    driveId,
    access,
    generation: generation as number,
    sealedKey: parseSealedKey(sealedKey),
  };
}

/**
 * Validates a Drive Key sealed to an Agent, which the Coordinator can't open, and returns it
 * in lowercase.
 *
 * @throws {CoordinatorError} 400 if it is not hex of a plausible size.
 */
export function parseSealedKey(value: unknown): Hex {
  if (!isHexBytes(value, SEALED_KEY_MIN_BYTES, SEALED_KEY_MAX_BYTES)) {
    throw badRequest(
      `sealedKey must be ${SEALED_KEY_MIN_BYTES} to ${SEALED_KEY_MAX_BYTES} bytes of 0x-prefixed hex`,
    );
  }
  return value.toLowerCase() as Hex;
}

function isAgentName(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    // Counted in code points, as the Client counts characters.
    Array.from(value).length <= MAX_AGENT_NAME_CHARS &&
    value.trim() === value &&
    // oxlint-disable-next-line no-control-regex -- control characters are what it looks for.
    !/[\u0000-\u001f\u007f-\u009f]/.test(value)
  );
}
