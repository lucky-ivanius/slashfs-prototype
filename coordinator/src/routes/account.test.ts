import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { call } from "../test/drives.ts";
import { bearer, withClerkJwks } from "../test/sign-in.ts";

beforeEach(() => {
  vi.stubGlobal(
    "fetch",
    withClerkJwks(() => Promise.reject(new Error("the account routes call nothing else"))),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

let users = 0;
/** A Clerk user no other test has used, so each test starts with a fresh account. */
async function newUser(): Promise<{ userId: string; authorization: string }> {
  users += 1;
  const userId = `user_account${users}`;
  return { userId, authorization: await bearer(userId) };
}

/** A random device ID made from `n`: 16 bytes of 0x-prefixed hex. */
function deviceId(n: number): string {
  return `0x${n.toString(16).padStart(2, "0").repeat(16)}`;
}

async function json(response: Response | Promise<Response>): Promise<unknown> {
  return (await response).json();
}

describe("the devices that opened the account's Drives", () => {
  it("start at none, and count each device once however often it opens Drives", async () => {
    const alice = await newUser();
    expect(await json(call("GET", "/v1/account", alice))).toMatchObject({ devices: 0 });

    const first = await call("PUT", `/v1/account/devices/${deviceId(1)}`, alice);
    await call("PUT", `/v1/account/devices/${deviceId(1)}`, alice);

    expect(first.status).toBe(200);
    expect(await first.json()).toEqual({
      userId: alice.userId,
      publicKey: null,
      devices: 1,
      recoveryKeyCopied: false,
    });
    expect(await json(call("GET", "/v1/account", alice))).toMatchObject({ devices: 1 });
  });

  it("count a second device", async () => {
    const alice = await newUser();
    await call("PUT", `/v1/account/devices/${deviceId(1)}`, alice);

    const second = await call("PUT", `/v1/account/devices/${deviceId(2)}`, alice);

    expect(await second.json()).toMatchObject({ devices: 2 });
  });

  it("are the account's own", async () => {
    const alice = await newUser();
    const bob = await newUser();
    await call("PUT", `/v1/account/devices/${deviceId(1)}`, alice);

    expect(await json(call("GET", "/v1/account", bob))).toMatchObject({ devices: 0 });
  });

  it.each([
    ["too short", "0xabcd"],
    ["without 0x", "ab".repeat(16)],
    ["not hex", `0x${"zz".repeat(16)}`],
  ])("refuse a device ID that is %s", async (_why, id) => {
    const alice = await newUser();

    const response = await call("PUT", `/v1/account/devices/${id}`, alice);

    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ error: "bad_request" });
    expect(await json(call("GET", "/v1/account", alice))).toMatchObject({ devices: 0 });
  });

  it("keep a device ID in lowercase, so its uppercase spelling is the same device", async () => {
    const alice = await newUser();
    await call("PUT", `/v1/account/devices/0x${"ab".repeat(16)}`, alice);

    const again = await call("PUT", `/v1/account/devices/0x${"AB".repeat(16)}`, alice);

    expect(await again.json()).toMatchObject({ devices: 1 });
  });
});

describe("whether the user copied their Recovery Key", () => {
  it("is false at first, and stays true once recorded", async () => {
    const alice = await newUser();
    expect(await json(call("GET", "/v1/account", alice))).toMatchObject({
      recoveryKeyCopied: false,
    });

    const copied = await call("PUT", "/v1/account/recovery-key-copied", alice);
    await call("PUT", "/v1/account/recovery-key-copied", alice);

    expect(copied.status).toBe(200);
    expect(await copied.json()).toMatchObject({ recoveryKeyCopied: true });
    expect(await json(call("GET", "/v1/account", alice))).toMatchObject({
      recoveryKeyCopied: true,
    });
  });
});
