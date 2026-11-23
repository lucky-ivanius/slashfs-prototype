/** Calls to the Drive routes, and the values they carry, for tests. */

import { exports } from "cloudflare:workers";
import type { Hex } from "viem";

import { type LeaseHolder, parseHolder } from "../lib/drive-request.ts";
import { isObject } from "../lib/validate.ts";

/** A Drive ID made from `n`. Tests pick numbers no other test in the file uses. */
export function driveId(n: number): Hex {
  return `0x${n.toString(16).padStart(64, "0")}`;
}

/**
 * Stand-in bytes for a Drive Key wrapped under a Master Key. The Coordinator can't open it and
 * never tries, so any bytes of a plausible size do.
 */
export function wrappedKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(96)}`;
}

/** A Writer Lease holder ID made from `n`: what one mount calls itself. */
export function holder(n: number): LeaseHolder {
  return parseHolder(`0x${n.toString(16).padStart(64, "f")}`);
}

/** A Head pointing at a root folder node in the Pack with sequence number `txSeq`. */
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

/** Claims a Drive's Writer Lease for `by`, and fails the test unless `by` then holds it. */
export async function claimLease(authorization: string, id: Hex, by: LeaseHolder): Promise<void> {
  const response = await call("PUT", `/v1/drives/${id}/lease`, {
    authorization,
    body: { holder: by },
  });
  const claim: unknown = await response.json();
  if (!isObject(claim) || claim.status !== "held") {
    throw new Error(
      `claiming the lease of ${id} failed: ${response.status} ${JSON.stringify(claim)}`,
    );
  }
}

/** Creates a Drive for the signed-in caller, and fails the test if the Coordinator refuses. */
export async function createDrive(
  authorization: string,
  id: Hex,
  key: Hex = wrappedKey(1),
): Promise<void> {
  const response = await call("POST", "/v1/drives", {
    authorization,
    body: { driveId: id, wrappedKey: key },
  });
  if (response.status !== 201) {
    throw new Error(`creating Drive ${id} failed: ${response.status} ${await response.text()}`);
  }
}
