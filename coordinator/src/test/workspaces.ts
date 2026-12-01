import type { Hex } from "viem";
import { expect } from "vite-plus/test";

import { ACCEPTING_USER, type FakeClerk } from "./clerk.ts";
import { call, driveId, publicKey, wrappedKey } from "./drives.ts";
import { bearer } from "./sign-in.ts";
import { membershipCreated, sendWebhook } from "./webhooks.ts";

export type Account = { userId: string; email: string; authorization: string };

let accounts = 0;

export async function newAccount(
  clerk: FakeClerk,
  prefix: string,
  options: { setUp?: boolean; user?: Parameters<FakeClerk["addUser"]>[2] } = {},
): Promise<Account & { publicKey: Hex }> {
  accounts += 1;
  const userId = `user_${prefix}${accounts}`;
  const email = `${prefix}${accounts}@example.com`;
  clerk.addUser(userId, email, options.user);
  const authorization = await bearer(userId);
  const key = accountKey(accounts);
  if (options.setUp ?? true) {
    const stored = await call("PUT", "/v1/account/key", {
      authorization,
      body: { publicKey: key },
    });
    expect(stored.status).toBe(200);
  }
  return { userId, email, authorization, publicKey: key };
}

function accountKey(n: number): Hex {
  return publicKey((n % 250) + 1);
}

export function sealedWorkspaceKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(80)}`;
}

export function previousWorkspaceKey(n: number): Hex {
  return `0x${n.toString(16).padStart(2, "0").repeat(72)}`;
}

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

export async function invite(admin: Account, workspaceId: string, email: string): Promise<void> {
  const invited = await call("POST", `/v1/workspaces/${workspaceId}/invitations`, {
    ...admin,
    body: { email },
  });
  expect(invited.status).toBe(204);
}

export async function accept(member: Account, workspaceId: string): Promise<void> {
  const listed = (await (await call("GET", "/v1/invitations", member)).json()) as {
    invitations: { workspaceId: string; acceptUrl: string | null }[];
  };
  const link = listed.invitations.find((i) => i.workspaceId === workspaceId)?.acceptUrl;
  expect(link).toEqual(expect.any(String));
  const opened = await fetch(link ?? "", { headers: { [ACCEPTING_USER]: member.userId } });
  expect(opened.status).toBe(200);
  const told = await sendWebhook(membershipCreated(workspaceId, member.userId));
  expect(told.status).toBe(204);
}

export async function sealTo(
  admin: Account,
  workspaceId: string,
  member: Account,
  generation = 1,
  sealedKey: Hex = sealedWorkspaceKey(2),
): Promise<Response> {
  return call("PUT", `/v1/workspaces/${workspaceId}/members/${member.userId}/key`, {
    ...admin,
    body: { generation, sealedKey },
  });
}

export async function addMember(
  admin: Account,
  workspaceId: string,
  member: Account,
  generation = 1,
): Promise<void> {
  await invite(admin, workspaceId, member.email);
  await accept(member, workspaceId);
  expect((await sealTo(admin, workspaceId, member, generation)).status).toBe(204);
}

let drives = 0;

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
