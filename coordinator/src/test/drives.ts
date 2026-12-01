import { exports } from "cloudflare:workers";
import type { Hex } from "viem";

import { isObject } from "../lib/validate.ts";

export function driveId(n: number): Hex {
  return `0x${n.toString(16).padStart(64, "0")}`;
}

export function wrappedKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(96)}`;
}

export function head(txSeq: number, offset = 0, length = 120) {
  return { txSeq, offset, length };
}

export function call(
  method: string,
  path: string,
  options: { authorization?: string; body?: unknown } = {},
): Promise<Response> {
  const headers: Record<string, string> = {};
  if (options.authorization !== undefined) {
    headers.authorization = options.authorization;
  }
  if (options.body !== undefined) {
    headers["content-type"] = "application/json";
  }
  return exports.default.fetch(`https://coordinator.test${path}`, {
    method,
    headers,
    body: options.body === undefined ? undefined : JSON.stringify(options.body),
  });
}

export function wrappedWorkspaceKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(72)}`;
}

export function publicKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(32)}`;
}

export async function personalWorkspace(authorization: string): Promise<string> {
  const response = await call("PUT", "/v1/workspaces/personal", {
    authorization,
    body: { wrappedKey: wrappedWorkspaceKey(1) },
  });
  const workspace: unknown = await response.json();
  if (!isObject(workspace) || typeof workspace.workspaceId !== "string") {
    throw new Error(
      `setting up the personal Workspace failed: ${response.status} ${JSON.stringify(workspace)}`,
    );
  }
  return workspace.workspaceId;
}

export async function createDrive(
  authorization: string,
  id: Hex,
  key: Hex = wrappedKey(1),
): Promise<void> {
  const workspaceId = await personalWorkspace(authorization);
  const response = await call("POST", "/v1/drives", {
    authorization,
    body: { workspaceId, driveId: id, generation: 1, wrappedKey: key },
  });
  if (response.status !== 201) {
    throw new Error(`creating Drive ${id} failed: ${response.status} ${await response.text()}`);
  }
}
