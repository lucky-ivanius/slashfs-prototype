/**
 * The invitations to shared Workspaces sent to one email address (SPEC §4.2, ADR-0022). One
 * instance per email address, in lowercase, as Clerk keeps them.
 *
 * An Admin invites an email address whether or not an account has it, and the Coordinator
 * answers the same either way, so this keeps invitations nobody may ever read. Only an
 * account whose verified email address this is sees them, and only the Workspace's name and
 * who invited them: nothing of the Workspace shows before they accept. One Workspace has at
 * most one invitation here; inviting again replaces it.
 */

import { DurableObject } from "cloudflare:workers";

/** The most invitations one email address keeps, which bounds the work of listing them. */
export const MAX_INVITATIONS_PER_EMAIL = 100;

/** One invitation, as the invitee sees it. */
export type Invitation = {
  /** The shared Workspace's ID: its Clerk Organization's. */
  workspaceId: string;
  /** The Workspace's name when the invitation was sent. */
  name: string;
  /** The Admin who sent it, by Clerk user ID, and their name, or email when Clerk has none. */
  invitedBy: { userId: string; name: string | null };
  /** When it was sent, in milliseconds since the Unix epoch. */
  invitedAt: number;
};

/**
 * - `invited`: the invitation is kept, replacing the Workspace's earlier one.
 * - `full`: the address has {@link MAX_INVITATIONS_PER_EMAIL} invitations to other
 *   Workspaces. Nothing changed.
 */
export type InviteResult = { outcome: "invited" | "full" };

const PREFIX = "invitation:";

export class InvitationBox extends DurableObject<CloudflareBindings> {
  /** Keeps `invitation`, unless the box is full. */
  invite(invitation: Invitation): InviteResult {
    const key = PREFIX + invitation.workspaceId;
    if (
      this.ctx.storage.kv.get(key) === undefined &&
      this.#keys().length >= MAX_INVITATIONS_PER_EMAIL
    ) {
      return { outcome: "full" };
    }
    this.ctx.storage.kv.put<Invitation>(key, invitation);
    return { outcome: "invited" };
  }

  /** Every invitation kept, in Workspace ID order. */
  list(): Invitation[] {
    return Array.from(
      this.ctx.storage.kv.list<Invitation>({ prefix: PREFIX }),
      ([, invitation]) => invitation,
    );
  }

  /** The invitation to `workspaceId`, or null if there is none. */
  get(workspaceId: string): Invitation | null {
    return this.ctx.storage.kv.get<Invitation>(PREFIX + workspaceId) ?? null;
  }

  /** Forgets the invitation to `workspaceId`, if there is one. */
  remove(workspaceId: string): void {
    this.ctx.storage.kv.delete(PREFIX + workspaceId);
  }

  #keys(): string[] {
    return Array.from(this.ctx.storage.kv.list({ prefix: PREFIX }), ([key]) => key);
  }
}
