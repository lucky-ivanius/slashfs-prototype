/**
 * One Workspace's state (SPEC §4.2, ADR-0016): its Workspace Key, as the Coordinator can't
 * open it, its Drive Key Generation, and the IDs of its Drives. One instance per Workspace
 * ID. A personal Workspace's ID is its account's Clerk user ID, and its Workspace Key is
 * wrapped under that account's Master Key.
 *
 * Each Drive's own state lives in its {@link DriveState}, which records the Workspace it
 * belongs to and is the one to ask. The list here only says where to look: an ID can outlive
 * a Drive creation that failed half-way, so readers check each Drive and skip the ones that
 * aren't this Workspace's.
 */

import { DurableObject } from "cloudflare:workers";
import type { Hex } from "viem";

/** The most Drives one Workspace may have, which bounds the work of listing them. */
export const MAX_DRIVES_PER_WORKSPACE = 100;

/** The Drive Key Generation a new Workspace starts at. */
export const FIRST_GENERATION = 1;

/** A Workspace as its Members see it. */
export type WorkspaceRecord = {
  workspaceId: string;
  personal: boolean;
  /** The current Drive Key Generation, from 1. */
  generation: number;
  /** The Workspace Key, wrapped under the account's Master Key. */
  wrappedKey: Hex;
};

/**
 * - `created`: the Workspace is new, at the first generation.
 * - `exists`: it was set up already with this key, so a retry changes nothing.
 * - `taken`: it was set up already with another key, which it keeps.
 */
export type CreateWorkspaceResult =
  | { outcome: "created" | "exists"; workspace: WorkspaceRecord }
  | { outcome: "taken" };

/**
 * - `added`: the Drive is listed in the Workspace.
 * - `not_found`: the Workspace isn't set up yet.
 * - `old_generation`: the Drive Key was wrapped for another generation than the
 *   Workspace's, so its Members couldn't open it. Nothing changed.
 * - `full`: the Workspace has {@link MAX_DRIVES_PER_WORKSPACE} other Drives.
 */
export type AddDriveResult = { outcome: "added" | "not_found" | "old_generation" | "full" };

const KEY = "workspace";
const DRIVE_PREFIX = "drive:";

export class WorkspaceState extends DurableObject<CloudflareBindings> {
  /** Sets up the personal Workspace of `userId`, whose ID this instance is named by. */
  createPersonal(userId: string, wrappedKey: Hex): CreateWorkspaceResult {
    const stored = this.get();
    if (stored === null) {
      const workspace: WorkspaceRecord = {
        workspaceId: userId,
        personal: true,
        generation: FIRST_GENERATION,
        wrappedKey,
      };
      this.ctx.storage.kv.put<WorkspaceRecord>(KEY, workspace);
      return { outcome: "created", workspace };
    }
    return stored.wrappedKey === wrappedKey
      ? { outcome: "exists", workspace: stored }
      : { outcome: "taken" };
  }

  /** The Workspace, or null before it is set up. */
  get(): WorkspaceRecord | null {
    return this.ctx.storage.kv.get<WorkspaceRecord>(KEY) ?? null;
  }

  /** Lists `driveId` in the Workspace, for a Drive Key wrapped for `generation`. */
  addDrive(driveId: Hex, generation: number): AddDriveResult {
    const workspace = this.get();
    if (workspace === null) {
      return { outcome: "not_found" };
    }
    if (generation !== workspace.generation) {
      return { outcome: "old_generation" };
    }
    const key = DRIVE_PREFIX + driveId;
    if (this.ctx.storage.kv.get(key) !== undefined) {
      return { outcome: "added" };
    }
    if (this.drives().length >= MAX_DRIVES_PER_WORKSPACE) {
      return { outcome: "full" };
    }
    this.ctx.storage.kv.put(key, true);
    return { outcome: "added" };
  }

  removeDrive(driveId: Hex): void {
    this.ctx.storage.kv.delete(DRIVE_PREFIX + driveId);
  }

  /** The IDs of the Workspace's Drives, in Drive ID order. */
  drives(): Hex[] {
    return Array.from(this.ctx.storage.kv.list({ prefix: DRIVE_PREFIX }), ([key]) =>
      key.slice(DRIVE_PREFIX.length),
    ) as Hex[];
  }
}
