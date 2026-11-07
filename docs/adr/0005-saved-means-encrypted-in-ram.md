# A file counts as saved once it is encrypted in RAM, not once it is on 0G

The NFS server answers an app's `close()` and `fsync()` as soon as the data sits encrypted in the client's RAM buffer. Upload and Commit happen a few seconds later. Making `close()` wait for 0G would cost several seconds per file: each upload needs an on-chain transaction, at least one 1-second log-entry poll, and the segment upload. Tools that write many files one after another would become unusable; a `git clone` of 5,000 files would take hours.

## Consequences

- Data is Pending between save and Commit. A crash, kill, or power loss in that window loses it, without warning the app.
- The amount at risk is capped by the write buffer: RAM/8, clamped to 256 MiB–1 GiB. When the buffer is full, the server delays WRITE replies; it never sends `JUKEBOX` or `NOSPC` for this. Under macOS memory pressure the cap and the read cache shrink: halved on WARN, to their floors on CRITICAL (SPEC §5.5.2).
- `proofs status` shows how much data is Pending, and unmount or quit blocks until nothing is Pending.
- The stock `nfsserve` behavior (every WRITE replied as `FILE_SYNC`) fits this model. A future "durable save" mode would need UNSTABLE writes and a real COMMIT handler.
