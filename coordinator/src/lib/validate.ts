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

/**
 * The smallest wrapped key: a 24-byte nonce, the 32-byte key and a 16-byte tag. A wrapped
 * Drive Key also seals the Drive's name, so most are longer.
 */
export const WRAPPED_KEY_MIN_BYTES = 72;

/** Room for a key and a long Drive name, with plenty to spare. */
export const WRAPPED_KEY_MAX_BYTES = 512;

/**
 * Validates a key wrapped on the user's Mac, which the Coordinator can't open, and returns it
 * in lowercase.
 *
 * @throws {CoordinatorError} 400 if it is not hex of a plausible size.
 */
export function parseWrappedKey(value: unknown): Hex {
  if (!isHexBytes(value, WRAPPED_KEY_MIN_BYTES, WRAPPED_KEY_MAX_BYTES)) {
    throw badRequest(
      `wrappedKey must be ${WRAPPED_KEY_MIN_BYTES} to ${WRAPPED_KEY_MAX_BYTES} bytes of 0x-prefixed hex`,
    );
  }
  return value.toLowerCase() as Hex;
}
