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

const WORKSPACE_ID = /^[A-Za-z0-9_]{1,64}$/;

export type SetPublicKeyRequest = { publicKey: Hex };

export type CreatePersonalWorkspaceRequest = { wrappedKey: Hex };

export type CreateSharedWorkspaceRequest = { name: string };

export type SetUpSharedWorkspaceRequest = { sealedKey: Hex };

export type InviteRequest = { email: string };

export type SealForMemberRequest = { generation: number; sealedKey: Hex };

export const MAX_WORKSPACE_NAME_CHARS = 64;

const MAX_EMAIL_CHARS = 254;

const USER_ID = /^user_[A-Za-z0-9]{1,59}$/;

export function parseWorkspaceId(value: unknown): string {
  if (typeof value !== "string" || !WORKSPACE_ID.test(value)) {
    throw badRequest("workspaceId must be a Clerk user or Organization ID");
  }
  return value;
}

export function parseSetPublicKey(body: unknown): SetPublicKeyRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  if (!isBytes32(body.publicKey)) {
    throw badRequest("publicKey must be 32 bytes of 0x-prefixed hex");
  }
  return { publicKey: body.publicKey.toLowerCase() as Hex };
}

export function parseCreatePersonalWorkspace(body: unknown): CreatePersonalWorkspaceRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  return { wrappedKey: parseWrappedKey(body.wrappedKey) };
}

export function parseDeviceId(value: unknown): Hex {
  if (!isHexBytes(value, 16, 16)) {
    throw badRequest("deviceId must be 16 bytes of 0x-prefixed hex");
  }
  return value.toLowerCase() as Hex;
}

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

export function parseSetUpSharedWorkspace(body: unknown): SetUpSharedWorkspaceRequest {
  if (!isObject(body)) {
    throw badRequest("the body must be a JSON object");
  }
  return { sealedKey: parseSealedKey(body.sealedKey) };
}

/** Returns the email address trimmed and in lowercase, as Clerk keeps them */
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

export function parseUserId(value: unknown): string {
  if (typeof value !== "string" || !USER_ID.test(value)) {
    throw badRequest("userId must be a Clerk user ID");
  }
  return value;
}

const PREVIOUS_KEY_BYTES = 72;

export const MAX_MEMBERS_PER_GENERATION = 1000;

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
