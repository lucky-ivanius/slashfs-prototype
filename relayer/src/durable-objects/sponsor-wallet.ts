/**
 * The sponsor wallet's nonce keeper (SPEC §4.2). Every Commit from every user is paid for
 * by one wallet, and two transactions sent with the same nonce collide, so a single
 * instance of this Durable Object signs and sends them one at a time.
 *
 * Only signing and sending is serialized. Gas estimation happens before, in the Worker, and
 * waiting for the receipt happens after, so a slow block never holds up the next Commit.
 *
 * The next nonce lives in memory. It is read from the chain (pending transactions included)
 * the first time, after any send that failed or whose outcome is unknown, and after the
 * Worker gives up waiting for a receipt, so a restart, a lost reply or a dropped
 * transaction never leaves a gap that later Commits queue behind.
 *
 * Each signed transaction goes to the node exactly once. viem's automatic retries are off
 * here: a retried send whose first try had landed would come back "nonce too low", and
 * re-signing it would pay for the Commit twice.
 */

import { DurableObject } from "cloudflare:workers";
import { BaseError, type Hex, RpcRequestError, createPublicClient, http, keccak256 } from "viem";

import { chainOf, flowAddress, sponsorAccount } from "../lib/chain.ts";
import { errorMessage } from "../lib/errors.ts";

/** How many times one transaction is re-signed after a nonce conflict. */
const NONCE_RETRIES = 3;

/** A Flow call for the sponsor wallet to sign and send. */
export type SponsoredCall = { data: Hex; value: bigint; gas: bigint; gasPrice: bigint };

/**
 * What became of a {@link SponsoredCall}. It comes back as a value, not a thrown error,
 * because errors lose their type and details crossing the Durable Object boundary.
 *
 * - `sent`: the node accepted the transaction.
 * - `refused`: the node turned it down, so it will never land.
 * - `unknown`: the reply was lost. The transaction may land, under `hash`.
 */
export type SendResult =
  | { outcome: "sent"; hash: Hex }
  | { outcome: "refused"; reason: string }
  | { outcome: "unknown"; hash: Hex; reason: string };

export class SponsorWallet extends DurableObject<CloudflareBindings> {
  #nextNonce: number | undefined;
  #queue: Promise<unknown> = Promise.resolve();

  /**
   * Signs `call` to the Flow contract with the next nonce and sends it. Calls run strictly
   * one after another.
   */
  send(call: SponsoredCall): Promise<SendResult> {
    return this.#oneAtATime(() => this.#send(call));
  }

  /** Re-reads the next nonce from the chain before the next send. */
  forgetNonce(): Promise<void> {
    return this.#oneAtATime(async () => {
      this.#nextNonce = undefined;
    });
  }

  async #send(call: SponsoredCall): Promise<SendResult> {
    const env = this.env;
    const client = createPublicClient({
      chain: chainOf(env),
      transport: http(env.ZG_EVM_RPC, { retryCount: 0 }),
    });
    let account;
    try {
      account = sponsorAccount(env);
    } catch (error) {
      return { outcome: "refused", reason: errorMessage(error) };
    }
    const pendingNonce = () =>
      client.getTransactionCount({ address: account.address, blockTag: "pending" });

    for (let attempt = 1; ; attempt++) {
      let signed: Hex;
      let nonce: number;
      try {
        nonce = this.#nextNonce ?? (await pendingNonce());
        signed = await account.signTransaction({
          type: "legacy",
          chainId: chainOf(env).id,
          to: flowAddress(env),
          nonce,
          ...call,
        });
      } catch (error) {
        console.error("the sponsor wallet could not prepare a Commit", error);
        return { outcome: "refused", reason: errorMessage(error) };
      }

      try {
        const hash = await client.sendRawTransaction({ serializedTransaction: signed });
        this.#nextNonce = nonce + 1;
        return { outcome: "sent", hash };
      } catch (error) {
        this.#nextNonce = undefined;
        const answered =
          error instanceof BaseError && error.walk((e) => e instanceof RpcRequestError);
        if (!answered) {
          // The request may have reached the node. Only the chain can say.
          console.error("lost the node's reply to a sponsored transaction", error);
          return { outcome: "unknown", hash: keccak256(signed), reason: errorMessage(error) };
        }
        const message = error instanceof Error ? error.message : String(error);
        if (/already known/i.test(message)) {
          // The node has this exact transaction already.
          this.#nextNonce = nonce + 1;
          return { outcome: "sent", hash: keccak256(signed) };
        }
        if (
          /nonce too low|replacement transaction underpriced/i.test(message) &&
          attempt < NONCE_RETRIES
        ) {
          // Something else used this nonce. The chain's count can lag, so never go back.
          try {
            this.#nextNonce = Math.max(await pendingNonce(), nonce + 1);
          } catch {
            this.#nextNonce = nonce + 1;
          }
          continue;
        }
        console.error("the node refused a sponsored transaction", error);
        return { outcome: "refused", reason: errorMessage(error) };
      }
    }
  }

  #oneAtATime<T>(task: () => Promise<T>): Promise<T> {
    const run = this.#queue.then(task, task);
    this.#queue = run.catch(() => undefined);
    return run;
  }
}
