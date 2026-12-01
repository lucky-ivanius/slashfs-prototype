import { forgetMemberships, membershipOf } from "./membership.ts";

/**
 * Safe to repeat, so a retried webhook finishes what a failed one started. Someone Clerk counts
 * as a Member again keeps their key
 */
export async function removeMember(
  env: CloudflareBindings,
  workspaceId: string,
  userId: string,
): Promise<void> {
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
