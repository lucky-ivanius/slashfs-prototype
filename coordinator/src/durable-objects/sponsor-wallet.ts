import { DurableObject } from "cloudflare:workers";
import { BaseError, type Hex, RpcRequestError, createPublicClient, http, keccak256 } from "viem";

import { chainOf, flowAddress, sponsorAccount } from "../lib/chain.ts";
import { errorMessage } from "../lib/errors.ts";

const NONCE_RETRIES = 3;

export type SponsoredCall = { data: Hex; value: bigint; gas: bigint; gasPrice: bigint };

/**
 * Returned as a value because errors lose their type crossing the Durable Object boundary.
 * `unknown` means the reply was lost and the transaction may still land under `hash`
 */
export type SendResult =
  | { outcome: "sent"; hash: Hex }
  | { outcome: "refused"; reason: string }
  | { outcome: "unknown"; hash: Hex; reason: string };

export class SponsorWallet extends DurableObject<CloudflareBindings> {
  #nextNonce: number | undefined;
  #queue: Promise<unknown> = Promise.resolve();

  /**
   * Signs `call` with the next nonce and sends it to the node once. Calls run one at a time, so no
   * two share a nonce
   */
  send(call: SponsoredCall): Promise<SendResult> {
    return this.#oneAtATime(() => this.#send(call));
  }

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
          console.error("lost the node's reply to a sponsored transaction", error);
          return { outcome: "unknown", hash: keccak256(signed), reason: errorMessage(error) };
        }
        const message = error instanceof Error ? error.message : String(error);
        if (/already known/i.test(message)) {
          this.#nextNonce = nonce + 1;
          return { outcome: "sent", hash: keccak256(signed) };
        }
        if (
          /nonce too low|replacement transaction underpriced/i.test(message) &&
          attempt < NONCE_RETRIES
        ) {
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
