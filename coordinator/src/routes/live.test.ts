import { exports } from "cloudflare:workers";
import type { Hex } from "viem";
import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { call, createDrive, driveId, head } from "../test/drives.ts";
import { FakeClerk } from "../test/clerk.ts";
import { bearer, withClerkJwks } from "../test/sign-in.ts";

// One fake for the whole file: Clerk's client keeps the first `fetch` it is given.
const clerk = new FakeClerk();

beforeEach(() => {
  clerk.reset();
  vi.stubGlobal(
    "fetch",
    withClerkJwks(clerk.wrap(() => Promise.reject(new Error("Live Sync calls nothing but Clerk")))),
  );
});

afterEach(() => {
  vi.unstubAllGlobals();
});

let users = 0;
/** A Clerk user no other test has used. */
async function newUser(): Promise<string> {
  users += 1;
  return bearer(`user_live${users}`);
}

/** One Live Sync socket, with the messages it has received and not yet read. */
type Socket = {
  /** The next message, parsed, failing the test if none comes within a second. */
  next(): Promise<unknown>;
  /** Whether a message is waiting that `next` has not returned. */
  waiting(): boolean;
  send(message: unknown): void;
  close(): void;
};

function liveSync(authorization: string | undefined, id: Hex, upgrade = true) {
  const headers: Record<string, string> = {};
  if (authorization !== undefined) {
    headers.authorization = authorization;
  }
  if (upgrade) {
    headers.upgrade = "websocket";
  }
  return exports.default.fetch(`https://coordinator.test/v1/drives/${id}/live`, { headers });
}

/** What a socket hears right after the Head, for a Drive at its first generation. */
const FIRST_GENERATION = { type: "generation", generation: 1, needsGeneration: false };

/** Opens a Live Sync socket on Drive `id`, failing the test if the Coordinator refuses. */
async function connect(authorization: string, id: Hex): Promise<Socket> {
  const response = await liveSync(authorization, id);
  const ws = response.webSocket;
  if (response.status !== 101 || ws === null) {
    throw new Error(`Live Sync was refused: ${response.status} ${await response.text()}`);
  }
  ws.accept();
  const received: unknown[] = [];
  const readers: ((message: unknown) => void)[] = [];
  ws.addEventListener("message", (event) => {
    const message: unknown = JSON.parse(event.data as string);
    const reader = readers.shift();
    if (reader === undefined) {
      received.push(message);
    } else {
      reader(message);
    }
  });
  return {
    next() {
      if (received.length > 0) {
        return Promise.resolve(received.shift());
      }
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("no message came")), 1000);
        readers.push((message) => {
          clearTimeout(timer);
          resolve(message);
        });
      });
    },
    waiting: () => received.length > 0,
    send: (message) => ws.send(JSON.stringify(message)),
    close: () => ws.close(1000, "done"),
  };
}

function moveHead(authorization: string, id: Hex, body: unknown): Promise<Response> {
  return call("PUT", `/v1/drives/${id}/head`, { authorization, body });
}

describe("GET /v1/drives/:driveId/live", () => {
  it("pushes every Head move to every socket on the Drive", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(1));
    const first = await connect(alice, driveId(1));
    const second = await connect(alice, driveId(1));
    for (const socket of [first, second]) {
      expect(await socket.next()).toEqual({ type: "current", head: null });
      expect(await socket.next()).toEqual(FIRST_GENERATION);
    }

    await moveHead(alice, driveId(1), { expected: null, head: head(41) });
    await moveHead(alice, driveId(1), { expected: head(41), head: head(42) });

    for (const socket of [first, second]) {
      expect(await socket.next()).toEqual({ type: "head", head: head(41) });
      expect(await socket.next()).toEqual({ type: "head", head: head(42) });
    }
    first.close();
    second.close();
  });

  it("answers an ask with the Head now", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(2));
    await moveHead(alice, driveId(2), { expected: null, head: head(50) });
    const socket = await connect(alice, driveId(2));
    expect(await socket.next()).toEqual({ type: "current", head: head(50) });
    expect(await socket.next()).toEqual(FIRST_GENERATION);

    socket.send({ type: "ask" });

    expect(await socket.next()).toEqual({ type: "current", head: head(50) });
    socket.close();
  });

  it("pushes nothing for a swap that lost, or to the sockets of another Drive", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(3));
    await createDrive(alice, driveId(4));
    const other = await connect(alice, driveId(4));
    const socket = await connect(alice, driveId(3));
    await other.next();
    await other.next();
    await socket.next();
    await socket.next();

    await moveHead(alice, driveId(3), { expected: head(1), head: head(60) });
    await moveHead(alice, driveId(3), { expected: null, head: head(61) });

    expect(await socket.next()).toEqual({ type: "head", head: head(61) });
    // The answer comes after anything that was sent before it.
    other.send({ type: "ask" });
    expect(await other.next()).toEqual({ type: "current", head: null });
    expect(socket.waiting()).toBe(false);
    socket.close();
    other.close();
  });

  it("refuses a Drive in a Workspace the caller doesn't reach, as if it didn't exist", async () => {
    const alice = await newUser();
    const bob = await newUser();
    await createDrive(alice, driveId(5));

    const response = await liveSync(bob, driveId(5));

    expect(response.status).toBe(404);
    expect(await response.json()).toMatchObject({ error: "drive_not_found" });
  });

  it("refuses a caller who isn't signed in", async () => {
    const response = await liveSync(undefined, driveId(6));

    expect(response.status).toBe(401);
  });

  it("refuses a request that isn't a WebSocket upgrade", async () => {
    const alice = await newUser();
    await createDrive(alice, driveId(7));

    const response = await liveSync(alice, driveId(7), false);

    expect(response.status).toBe(426);
    expect(await response.json()).toMatchObject({ error: "upgrade_required" });
  });
});
