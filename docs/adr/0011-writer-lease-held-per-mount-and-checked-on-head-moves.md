# The Writer Lease is held per mount and checked on every Head move

Superseded by [ADR-0014](0014-several-writers-replace-the-writer-lease.md).

One device at a time may Commit to a Drive (SPEC §5.6). The Writer Lease lives in the Drive's Durable Object, next to the Head. Each mount names itself with a random 32-byte holder ID that it makes when it starts, and claims the lease with it. The holder renews it every 30 s, and a lease not renewed for 2 minutes has expired: the next device to claim it gets it. Until another device claims it, an expired lease stays its holder's, so a Mac that was offline for a while can still Commit when nobody took the Drive in the meantime. The Relayer moves a Head only for the holder (`not_lease_holder` otherwise), so the lease does not depend on every client behaving.

A take-over is a hand-over, not a seizure. `slashfs mount --take-over` records a request on the lease and asks again every 2 s. The holder sees the request when it next renews. It turns its mount read-only, Commits what is Pending, then releases the lease, which goes straight to the device that asked. If the holder has crashed it never answers, its lease expires, and the waiting device gets it then. A request lapses 10 s after the waiting device last asked, and a lease handed to a device that stopped asking lapses with it, so a take-over abandoned with Ctrl-C blocks the Drive for seconds, not minutes.

## Considered Options

- **One holder ID per Mac, kept in the Keychain**: rejected for now. A Mac that crashed and mounts again would get its own lease back at once, but two mounts or a `seed` on the same Mac would then share one identity and race for the Head. The status socket stops a second mount of a Drive on one Mac, but not a `seed`.
- **Check the lease only in the client**: rejected. A Mac that was offline past its expiry, while another Mac took the Drive, would come back and move the Head over the new holder's view. The compare-and-swap catches this only once the new holder has Committed, and then the new holder's own work is blocked.
- **A take-over that revokes the lease at once**: rejected. Everything Pending on the old holder would be lost, and SPEC §5.6 says the old holder Commits first.
- **Check the lease on Pack submission too** (`POST /v1/commits`): deferred. It would save the sponsor wallet the gas of Packs from a device that lost the lease. It needs the holder in the 0G storage adapter's Commit, and the Head check already keeps such Packs out of the Drive.
- **Push the take-over request to the holder** (a WebSocket on the Durable Object): deferred, with live sync (SPEC §11). Polling at the renewal interval needs nothing new.

## Consequences

- A take-over waits for the holder's next renewal, up to 30 s, plus its Commit. If the holder can never Commit (offline, or over quota) but keeps renewing, the take-over waits until the user stops it with Ctrl-C.
- A take-over abandoned after the holder saw it still leaves the old holder read-only; it has to be mounted again to write.
- After a crash, mounting again on the same Mac is read-only until the old lease expires; `--take-over` waits for that, up to 2 minutes. The launchd agent keeps its holder ID across restarts, so it gets its lease back at once (ADR-0012).
- A device that lost the lease while offline keeps its Pending changes in RAM but can't Commit them. Its mount turns read-only, and `slashfs status` and unmount say why.
- A mount that is read-only from the start is mounted `rdonly`, so macOS refuses writes with `EROFS` at once. A mount that hands its lease over stays mounted read-write as far as macOS knows; the server answers every change with `NFS3ERR_ROFS`.
- A read-only mount stays read-only and keeps the Head it started from, even after the lease frees up. Remounting picks up later Commits and the lease.
- `slashfs seed` holds the lease while it runs, renewing it as a mount does, and refuses a Drive mounted for writing elsewhere. A take-over waits for the seed to finish.
