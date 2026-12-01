import type { ContentfulStatusCode } from "hono/utils/http-status";
import { BaseError } from "viem";

/** A refusal the client sees as-is. Any other error that escapes a route is a 500 */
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

export function notSignedIn(reason: string): CoordinatorError {
  return new CoordinatorError(401, "not_signed_in", `${reason}; run \`slashfs login\``);
}

export function agentNotSignedIn(reason: string): CoordinatorError {
  return new CoordinatorError(401, "not_signed_in", reason);
}

export function errorMessage(error: unknown): string {
  if (error instanceof BaseError) {
    return error.details || error.shortMessage;
  }
  return error instanceof Error ? error.message : String(error);
}
