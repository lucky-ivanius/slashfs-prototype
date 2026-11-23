/** Checks shared by the request parsers. Each refusal is a 400 `bad_request`. */

import { type Hex, isHex } from "viem";

import { CoordinatorError } from "./errors.ts";

/**
 * Reads a request body as JSON.
 *
 * @throws {CoordinatorError} 400 if the body is not JSON.
 */
export async function readJson(request: { json(): Promise<unknown> }): Promise<unknown> {
  try {
    return await request.json();
  } catch {
    throw badRequest("the body must be JSON");
  }
}

export function badRequest(message: string): CoordinatorError {
  return new CoordinatorError(400, "bad_request", message);
}

export function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isBytes32(value: unknown): value is Hex {
  return typeof value === "string" && value.length === 66 && isHex(value, { strict: true });
}

/** `0x`-prefixed hex of a whole number of bytes, from `min` to `max` bytes long. */
export function isHexBytes(value: unknown, min: number, max: number): value is Hex {
  return (
    typeof value === "string" &&
    value.length % 2 === 0 &&
    value.length >= 2 + 2 * min &&
    value.length <= 2 + 2 * max &&
    isHex(value, { strict: true })
  );
}
