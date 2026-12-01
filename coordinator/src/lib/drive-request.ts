import type { Hex } from "viem";

import type { NewGeneration } from "../durable-objects/drive-state.ts";
import { MAX_AGENTS_PER_WORKSPACE } from "../durable-objects/workspace-state.ts";
import { parseAgentId, parseSealedKey } from "./agent-request.ts";
import { badRequest, isBytes32, isHexBytes, isObject, parseWrappedKey } from "./validate.ts";
import { parseWorkspaceId } from "./workspace-request.ts";

/** Where a Drive's root folder node lives: a Pack's sequence number, offset and length */
export type Head = { txSeq: number; offset: number; length: number };

export type CreateDriveRequest = {
  workspaceId: string;
  driveId: Hex;
  generation: number;
  wrappedKey: Hex;
};

export type MoveHeadRequest = {
  expected: Head | null;
  head: Head;
  generation: number;
};

const PREVIOUS_KEY_BYTES = 72;

export function parseDriveId(value: unknown): Hex {
  if (!isBytes32(value)) {
    throw badRequest("driveId must be 32 bytes of 0x-prefixed hex");
  }
  return value.toLowerCase() as Hex;
}

export function parseCreateDrive(body: unknown): CreateDriveRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const workspaceId = parseWorkspaceId(body.workspaceId);
  const driveId = parseDriveId(body.driveId);
  const { generation, wrappedKey } = body;
  if (!isCount(generation) || generation === 0) {
    throw badRequest("generation must be the Workspace Key's generation, from 1");
  }
  return { workspaceId, driveId, generation, wrappedKey: parseWrappedKey(wrappedKey) };
}

/** A missing `generation` means 1, as Clients made before Drive Key Generations send none */
export function parseMoveHead(body: unknown): MoveHeadRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  if (!("expected" in body)) {
    throw badRequest("expected must be the Head the Commit started from, or null");
  }
  const generation = body.generation ?? 1;
  if (!isCount(generation) || generation === 0) {
    throw badRequest("generation must be the Drive Key Generation the Commit was sealed with");
  }
  return {
    expected: body.expected === null ? null : parseHead(body.expected, "expected"),
    head: parseHead(body.head, "head"),
    generation,
  };
}

export function parseNewGeneration(body: unknown): NewGeneration {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  const { generation, previousKey, agents } = body;
  if (!isCount(generation) || generation < 2) {
    throw badRequest("generation must be the new Drive Key Generation, from 2");
  }
  const workspaceGeneration = body.workspaceGeneration ?? 1;
  if (!isCount(workspaceGeneration) || workspaceGeneration === 0) {
    throw badRequest(
      "workspaceGeneration must be the generation of the Workspace Key the key is wrapped under",
    );
  }
  const wrappedKey = parseWrappedKey(body.wrappedKey);
  if (!isHexBytes(previousKey, PREVIOUS_KEY_BYTES, PREVIOUS_KEY_BYTES)) {
    throw badRequest(`previousKey must be ${PREVIOUS_KEY_BYTES} bytes of 0x-prefixed hex`);
  }
  if (!Array.isArray(agents) || agents.length > MAX_AGENTS_PER_WORKSPACE) {
    throw badRequest(`agents must list up to ${MAX_AGENTS_PER_WORKSPACE} Agents`);
  }
  const sealed = agents.map((agent: unknown) => {
    if (!isObject(agent)) {
      throw badRequest("each of agents must be an object with agentId and sealedKey");
    }
    return { agentId: parseAgentId(agent.agentId), sealedKey: parseSealedKey(agent.sealedKey) };
  });
  if (new Set(sealed.map((a) => a.agentId)).size !== sealed.length) {
    throw badRequest("agents must name each Agent once");
  }
  return {
    generation,
    workspaceGeneration,
    wrappedKey,
    previousKey: previousKey.toLowerCase() as Hex,
    agents: sealed,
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
