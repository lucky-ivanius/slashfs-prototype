import { type Hex, isHex } from "viem";

import { CoordinatorError } from "./errors.ts";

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

export function isHexBytes(value: unknown, min: number, max: number): value is Hex {
  return (
    typeof value === "string" &&
    value.length % 2 === 0 &&
    value.length >= 2 + 2 * min &&
    value.length <= 2 + 2 * max &&
    isHex(value, { strict: true })
  );
}

export const WRAPPED_KEY_MIN_BYTES = 72;

export const WRAPPED_KEY_MAX_BYTES = 512;

export function parseWrappedKey(value: unknown): Hex {
  if (!isHexBytes(value, WRAPPED_KEY_MIN_BYTES, WRAPPED_KEY_MAX_BYTES)) {
    throw badRequest(
      `wrappedKey must be ${WRAPPED_KEY_MIN_BYTES} to ${WRAPPED_KEY_MAX_BYTES} bytes of 0x-prefixed hex`,
    );
  }
  return value.toLowerCase() as Hex;
}

export function isPlainName(value: unknown, max: number): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    Array.from(value).length <= max &&
    value.trim() === value &&
    // oxlint-disable-next-line no-control-regex -- control characters are what it looks for.
    !/[\u0000-\u001f\u007f-\u009f]/.test(value)
  );
}
