/**
 * Accounts, shared Workspaces and their Drives, made through the Coordinator's routes as a
 * Mac would, for tests that need several Members in one Workspace.
 */

import type { Hex } from "viem";
import { expect } from "vite-plus/test";

import type { FakeClerk } from "./clerk.ts";
import { call, driveId, publicKey, wrappedKey } from "./drives.ts";
import { bearer } from "./sign-in.ts";

export type Account = { userId: string; email: string; authorization: string };

let accounts = 0;

/**
 * A Clerk user no other test has used, named after `prefix`, signed up with an email
 * address and set up with a public key.
 */
export async function newAccount(clerk: FakeClerk, prefix: string): Promise<Account> {
  accounts += 1;
  const userId = `user_${prefix}${accounts}`;
  const email = `${prefix}${accounts}@example.com`;
  clerk.addUser(userId, email);
  const authorization = await bearer(userId);
  const stored = await call("PUT", "/v1/account/key", {
    authorization,
    body: { publicKey: accountKey(accounts) },
  });
  expect(stored.status).toBe(200);
  return { userId, email, authorization };
}

/** The public key {@link newAccount} stores for its `n`th account. */
function accountKey(n: number): Hex {
  return publicKey((n % 250) + 1);
}

/** Stand-in bytes for a Workspace Key sealed to a Member with HPKE. The Coordinator can't open it. */
export function sealedWorkspaceKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(80)}`;
}

/** Stand-in bytes for a Workspace Key encrypted under the one after it. */
export function previousWorkspaceKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(72)}`;
}

/** Makes a shared Workspace whose Admin is `admin`, sets it up, and returns its ID. */
export async function sharedWorkspace(admin: Account, name = "Acme"): Promise<string> {
  const made = await call("POST", "/v1/workspaces", { ...admin, body: { name } });
  expect(made.status).toBe(201);
  const { workspaceId } = (await made.json()) as { workspaceId: string };
  const setUp = await call("PUT", `/v1/workspaces/${workspaceId}`, {
    ...admin,
    body: { sealedKey: sealedWorkspaceKey(1) },
  });
  expect(setUp.status).toBe(201);
  return workspaceId;
}

/**
 * Adds `member` to the shared Workspace `workspaceId`, as its Admin `admin` does, with the
 * Workspace Key sealed to them at `generation`.
 */
export async function addMember(
  admin: Account,
  workspaceId: string,
  member: Account,
  generation = 1,
): Promise<void> {
  const added = await call("PUT", `/v1/workspaces/${workspaceId}/members/${member.userId}`, {
    ...admin,
    body: { generation, sealedKey: sealedWorkspaceKey(2) },
  });
  expect(added.status).toBe(204);
}

let drives = 0;

/** Creates a Drive in `workspaceId`, as `account` does, and returns its ID. */
export async function newDrive(
  account: Account,
  workspaceId: string,
  generation = 1,
): Promise<Hex> {
  drives += 1;
  const id = driveId(0x7b00 + drives);
  const created = await call("POST", "/v1/drives", {
    ...account,
    body: { workspaceId, driveId: id, generation, wrappedKey: wrappedKey(1) },
  });
  expect(created.status).toBe(201);
  return id;
}
