/**
 * The sponsor wallet's nonce keeper (SPEC §4.2). Every Commit from every user is paid for
 * by one wallet, and two transactions sent with the same nonce collide, so a single
 * instance of this Durable Object signs and sends them one at a time.
 *
 * Only signing and sending is serialized. Gas estimation happens before, in the Worker, and
 * waiting for the receipt happens after, so a slow block never holds up the next Commit.
 *
 * The next nonce lives in memory. It is read from the chain (pending transactions included)
 * the first time, and again after any send fails, so a restart or a lost reply never leaves
 * a gap.
 */

import { DurableObject } from "cloudflare:workers";
import { BaseError, type Hex, keccak256 } from "viem";

import { chainOf, flowAddress, publicClient, sponsorAccount } from "./chain.ts";

/** How many times one transaction is re-signed after a nonce conflict. */
const NONCE_RETRIES = 3;

/** A Flow call for the sponsor wallet to sign and send. */
export type SponsoredCall = { data: Hex; value: bigint; gas: bigint; gasPrice: bigint };

/**
 * What became of a {@link SponsoredCall}. A refusal comes back as a value, not a thrown
 * error, because errors lose their type and details crossing the Durable Object boundary.
 */
export type SendResult = { sent: true; hash: Hex } | { sent: false; reason: string };

export class SponsorWallet extends DurableObject<CloudflareBindings> {
  #nextNonce: number | undefined;
  #queue: Promise<unknown> = Promise.resolve();

  /**
   * Signs `call` to the Flow contract with the next nonce and sends it. It returns the hash
   * once the node accepted the transaction. Calls run strictly one after another.
   */
  async send(call: SponsoredCall): Promise<SendResult> {
    try {
      return { sent: true, hash: await this.#oneAtATime(() => this.#send(call)) };
    } catch (error) {
      console.error("the sponsor wallet could not send a Commit", error);
      return { sent: false, reason: errorReason(error) };
    }
  }

  async #send(call: SponsoredCall): Promise<Hex> {
    const env = this.env;
    const client = publicClient(env);
    const account = sponsorAccount(env);
    for (let attempt = 1; ; attempt++) {
      const nonce =
        this.#nextNonce ??
        (await client.getTransactionCount({ address: account.address, blockTag: "pending" }));
      const signed = await account.signTransaction({
        type: "legacy",
        chainId: chainOf(env).id,
        to: flowAddress(env),
        nonce,
        ...call,
      });
      try {
        const hash = await client.sendRawTransaction({ serializedTransaction: signed });
        this.#nextNonce = nonce + 1;
        return hash;
      } catch (error) {
        const message = errorText(error);
        // The node already has this exact transaction: an earlier reply was lost.
        if (/already known/i.test(message)) {
          this.#nextNonce = nonce + 1;
          return keccak256(signed);
        }
        this.#nextNonce = undefined;
        if (/nonce too low|replacement transaction underpriced/i.test(message)) {
          if (attempt < NONCE_RETRIES) {
            // Something else used this nonce. The chain's count can lag, so never go back.
            const pending = await client.getTransactionCount({
              address: account.address,
              blockTag: "pending",
            });
            this.#nextNonce = Math.max(pending, nonce + 1);
            continue;
          }
        }
        throw error;
      }
    }
  }

  #oneAtATime<T>(task: () => Promise<T>): Promise<T> {
    const run = this.#queue.then(task, task);
    this.#queue = run.catch(() => undefined);
    return run;
  }
}

/** The node's own words when it gave any (viem keeps them in `details`). */
function errorReason(error: unknown): string {
  if (error instanceof BaseError) {
    return error.details || error.shortMessage;
  }
  return error instanceof Error ? error.message : String(error);
}

function errorText(error: unknown): string {
  if (error instanceof Error) {
    const details = (error as { details?: unknown }).details;
    return `${error.message} ${typeof details === "string" ? details : ""}`;
  }
  return String(error);
}
