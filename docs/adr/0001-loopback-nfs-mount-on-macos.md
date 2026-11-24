# macOS mounts through a loopback NFSv3 server written in Rust

For the MVP, a Drive is mounted on macOS by running an NFSv3 server inside the Rust client on localhost and mounting it with `mount_nfs`. This keeps the client in a single language, works on older macOS releases, needs no kernel extension or System Settings approval, and has a working precedent (XetHub mounted multi-TB repos this way with the `nfsserve` crate). All mount code sits behind the `MountAdapter` interface so the backend can be swapped later.

## Considered Options

- **macFUSE**: rejected. It is a kernel extension, so on Apple Silicon the user must reboot into Recovery and lower boot security.
- **File Provider**: rejected. It keeps a decrypted on-disk replica, which breaks zero-disk, and it only mounts under `~/Library/CloudStorage/`. It also has no byte-range reads: an app that opens a file waits for the whole file to download, which breaks "open without downloading first".
- **Loopback SMB server**: rejected. macOS treats SMB mounts as network volumes too, so every app except Finder still gets the network-volume prompt (see Spike findings). SMB is a much larger, stateful protocol (sessions, authentication, signing, credits, oplocks and leases), and the one embeddable Rust SMB server we found (`smb-server`) dates from April 2026. SMB's gains, native extended attributes instead of `._*` files and locks the server can see, are not needed for the MVP. A shipping cloud drive with the same features (Finder access, byte-range streaming, works with existing apps, an agent-facing drive) uses a loopback SMB mount as its default, and its own permission text says those drives are network volumes.
- **FSKit**: deferred, and the long-term target. It needs a Swift app extension bridged to the Rust core, macOS 26 or later for filesystems that aren't backed by a disk, and the user must enable the extension in System Settings. The same shipping product has a Rust core behind a small sandboxed FSKit module, offered as an opt-in second mount method next to SMB. It needs macOS 26.4 or later for writes, and its volumes show as `fskit` in `mount`. Whether FSKit volumes avoid the network-volume prompt is untested; test it before choosing FSKit for that reason. FSKit would also store extended attributes natively, which removes the `._` AppleDouble files that NFSv3 needs (ADR-0010).

## Consequences

macOS treats the Drive as a network volume. The server has to work around the client's locking (mount with `locallocks`, since `nfsserve` has no lock manager), its extended-attribute traffic and `.DS_Store` writes, and its "server not responding" state. In the spike, macOS never set that state for a stall of 8 s or less.

The mount is `hard`, so if the client process dies every call on the Drive hangs until it comes back or the Drive is force-unmounted (`umount -f`, 1 s, calls fail with `EIO`). The launchd agent must restart the client quickly. With `locallocks`, file locks stay in each Mac's kernel and never reach the server; that was fine while one Writer Lease per Drive allowed only one Mac to write. Since ADR-0014 several Macs write at once, and a lock on one Mac is not seen on another: the per-path merge, not locks, decides between them.

## Spike findings (issue #1)

The Phase 0 spike ([`spikes/nfs-mount/`](../../spikes/nfs-mount/README.md)) gave a conditional go on macOS 26.5 (Apple Silicon): a normal user can mount and unmount with no password, no System Settings approval and no third-party kext. macOS 14 and 15 were not tested. The spike changes the mount design as follows:

- **Mount with `rsize=1048576,wsize=262144`, not `rwsize=1048576`.** With 512 KiB or 1 MiB writes, a WRITE reply of 30 ms or more makes the macOS client stop sending writes for 20–30 s at a time. Pending backpressure relies on delayed WRITE replies, so the write size must stay at or below 256 KiB. Keep `locallocks` and `hard`.
- **The `MountAdapter` overrides FSINFO** to advertise a 1 MiB preferred read size. `nfsserve`'s default (124 KiB) caps reads at 124 KiB whatever the mount options say.
- **Stall budget: stay well under 8 s per reply.** No stall of 8 s or less was flagged; the earliest flag came at 8.4 s, from 1–4 runs per delay. The SPEC's 4 s Chunk fetch timeout and 2 s WRITE hold fit inside it.

It also found a product consequence that no mount option avoided: **every app except Finder asks once for network-volume access** (a macOS privacy prompt), and its file calls block until the user answers. The mount itself needs no approval, but the SPEC §9 "no prompts" target is not met for apps, and onboarding must explain the prompt. The grant is stored per app. A command-line tool's grant can be keyed to its executable path, so a tool that installs each version at a new path is asked again after each update, and a process with no app to show the dialog (launchd jobs, cron, SSH sessions) can fail with `EPERM`.

**Decision after the spike: keep loopback NFS for the MVP.** No loopback network filesystem avoids the prompt (SMB has it too), NFS is the smaller protocol with a proven Rust server, and the spike has already measured it. The prompt is accepted and explained in onboarding (SPEC §8). An FSKit `MountAdapter` for macOS 26.4 and later stays the post-MVP target, next to NFS for older releases. SPEC §5.4, §6 and §9 carry the spike's numbers.
