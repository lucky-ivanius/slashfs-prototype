/**
 * Removing a Member from a shared Workspace (SPEC §5.6, ADR-0016, ADR-0017). Clerk keeps who
 * is a Member, so a Member removed in Clerk's dashboard, or through Clerk's API, reaches the
 * Coordinator as Clerk's `organizationMembership.deleted` webhook.
 *
 * {@link removeMember} refuses them at once: it forgets what Clerk said about them, so their
 * next call asks Clerk again, and the Workspace forgets the Workspace Key sealed to them. It
 * tells their Live Sync sockets they were removed and closes them, so their mounts unmount.
 * If a Workspace Key had been sealed to them, the Workspace and every one of its Drives then
 * need a new generation, which a remaining Member's app makes.
 *
 * A cache entry the webhook never reached runs out within 5 minutes, as every entry does.
 */

import { forgetMemberships, membershipOf } from "./membership.ts";

/**
 * Takes `userId`, whom Clerk no longer counts as a Member of `workspaceId`, out of the
 * Workspace. Doing it again changes nothing more, so a retried webhook finishes what a
 * failed one started. Clerk is asked first: a Member it counts again, as one added back
 * before a late webhook arrived, keeps their key.
 *
 * @throws {CoordinatorError} 502 `clerk_failed` if Clerk can't be asked; nothing but the
 *   cache entry changed then.
 */
export async function removeMember(
  env: CloudflareBindings,
  workspaceId: string,
  userId: string,
): Promise<void> {
  // First, so they are refused from now on, whatever fails below.
  await forgetMemberships(env, userId);
  if ((await membershipOf(env, userId, workspaceId)) !== null) {
    return;
  }
  const { drives, nextGeneration } =
    await env.WORKSPACE_STATE.getByName(workspaceId).removeMember(userId);
  await Promise.all(
    drives.map((driveId) =>
      env.DRIVE_STATE.getByName(driveId).removeMember(workspaceId, userId, nextGeneration),
    ),
  );
}
