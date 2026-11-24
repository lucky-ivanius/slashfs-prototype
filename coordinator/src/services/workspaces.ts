/**
 * The Workspaces an account can reach (SPEC §4.2, ADR-0016), each kept in its own
 * {@link WorkspaceState}. A Workspace the caller can't reach answers like one that doesn't
 * exist.
 */

import type { Hex } from "viem";

import type { WorkspaceRecord } from "../durable-objects/workspace-state.ts";
import { CoordinatorError } from "../lib/errors.ts";
import { personalWorkspaceId, reachableWorkspaces } from "./membership.ts";

/** What setting a Workspace up did: `created` is false when a retry found it set up. */
export type CreatedWorkspace = { created: boolean; workspace: WorkspaceRecord };

/**
 * Sets up `userId`'s personal Workspace, at the first Drive Key Generation, with its
 * Workspace Key wrapped under their Master Key. A retry with the same key changes nothing.
 *
 * @throws {CoordinatorError} 409 `workspace_exists` if it was set up with another key.
 */
export async function createPersonalWorkspace(
  env: CloudflareBindings,
  userId: string,
  wrappedKey: Hex,
): Promise<CreatedWorkspace> {
  const workspaceId = personalWorkspaceId(userId);
  const result = await env.WORKSPACE_STATE.getByName(workspaceId).createPersonal(
    workspaceId,
    wrappedKey,
  );
  if (result.outcome === "taken") {
    throw new CoordinatorError(
      409,
      "workspace_exists",
      "your personal Workspace was set up with another key; nothing was changed",
    );
  }
  return { created: result.outcome === "created", workspace: result.workspace };
}

/** Every Workspace `userId` can reach that is set up, in membership order. */
export async function listWorkspaces(
  env: CloudflareBindings,
  userId: string,
): Promise<WorkspaceRecord[]> {
  const workspaces = await Promise.all(
    reachableWorkspaces(userId).map((id) => env.WORKSPACE_STATE.getByName(id).get()),
  );
  return workspaces.filter((workspace) => workspace !== null);
}

/**
 * The refusal for a Workspace the caller can't reach or that isn't set up. Both read the same,
 * so nobody learns about Workspaces that aren't theirs.
 */
export function workspaceNotFound(workspaceId: string): CoordinatorError {
  return new CoordinatorError(
    404,
    "workspace_not_found",
    `you have no Workspace with ID ${workspaceId}`,
  );
}
