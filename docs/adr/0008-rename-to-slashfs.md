# Rename proofs to slashfs, with a clean break

The product was called proofs until this ADR and is now slashfs. The rename covers every identifier, not just the user-facing name: the binary, the crates (`slashfs-core`, `slashfs-zg`, `slashfs-nfs`, `slashfs-cli`), the `SLASHFS_*` env vars, the keychain service, the default mount folder, the Relayer Worker names and URLs, the Clerk OAuth app and the GitHub repo (`0verlabs/slashfs`). The name is always lowercase `slashfs`. Descriptions and summaries may write it `slashfs (/fs)`, but `/fs` never appears in an identifier. Reverse-DNS identifiers are based on `slashfs.com`, so the keychain service is `com.slashfs.session`. The default mount point is `~/slashfs/<Drive name>`, lowercase like every other identifier (ADR-0021 later moved each Drive to `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive ID>`). We renamed before the alpha, while there were no users, because keeping `proofs` in internal identifiers would leave the code with two names forever.

## Consequences

- The rename is a clean break. The client doesn't read the old `PROOFS_*` env vars, doesn't migrate the old keychain entry, and ships no `proofs` alias. Existing sign-ins are lost, and everyone runs `slashfs login` again.
- Durable Objects belong to one Worker, so the renamed dev Worker starts with empty `UserQuota` storage and every Galileo quota resets. `SponsorWallet` loses nothing, because it reads its nonce from the chain.
- ADRs 0001 to 0007, closed issues and `spikes/` keep the old name, because they record what was true when they were written. There, `proofs` means slashfs, and `proofs-zg`, `proofs-core` and the other crates are today's `slashfs-*` crates.
