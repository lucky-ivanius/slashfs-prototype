import type { Hex } from "viem";

import { parseDriveId } from "./drive-request.ts";
import { badRequest, isBytes32, isHexBytes, isObject, isPlainName } from "./validate.ts";

export type AgentAccess = "read_write" | "read_only";

export type AgentDriveGrant = {
  driveId: Hex;
  access: AgentAccess;
  generation: number;
  sealedKey: Hex;
};

export type CreateAgentRequest = {
  name: string;
  publicKey: Hex;
  drives: AgentDriveGrant[];
};

export const MAX_AGENT_NAME_CHARS = 64;

export const MAX_AGENT_DRIVES = 100;

const SEALED_KEY_MIN_BYTES = 80;

const SEALED_KEY_MAX_BYTES = 512;

export function parseAgentId(value: unknown): Hex {
  if (!isHexBytes(value, 16, 16)) {
    throw badRequest("agentId must be 16 bytes of 0x-prefixed hex");
  }
  return value.toLowerCase() as Hex;
}

export function parseCreateAgent(body: unknown): CreateAgentRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const { name, publicKey, drives } = body;
  if (!isPlainName(name, MAX_AGENT_NAME_CHARS)) {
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

/** Checks only the size of a key sealed with HPKE, which the Coordinator can't open */
export function parseSealedKey(value: unknown): Hex {
  if (!isHexBytes(value, SEALED_KEY_MIN_BYTES, SEALED_KEY_MAX_BYTES)) {
    throw badRequest(
      `sealedKey must be ${SEALED_KEY_MIN_BYTES} to ${SEALED_KEY_MAX_BYTES} bytes of 0x-prefixed hex`,
    );
  }
  return value.toLowerCase() as Hex;
}
