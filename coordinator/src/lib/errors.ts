import type { ContentfulStatusCode } from "hono/utils/http-status";
import { BaseError } from "viem";

/**
 * A refusal the client should see as-is: an HTTP status, a stable machine-readable code and
 * a sentence a user can act on. Anything else that escapes a route is a 500.
 */
export class CoordinatorError extends Error {
  readonly status: ContentfulStatusCode;
  readonly code: string;
  readonly details: Record<string, unknown>;

  constructor(
    status: ContentfulStatusCode,
    code: string,
    message: string,
    details: Record<string, unknown> = {},
  ) {
    super(message);
    this.name = "CoordinatorError";
    this.status = status;
    this.code = code;
    this.details = details;
  }

  toJSON(): Record<string, unknown> {
    return { error: this.code, message: this.message, ...this.details };
  }
}

/** The shortest useful account of an error: the node's own words when viem kept them. */
export function errorMessage(error: unknown): string {
  if (error instanceof BaseError) {
    return error.details || error.shortMessage;
  }
  return error instanceof Error ? error.message : String(error);
}
