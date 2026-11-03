# macOS mounts through a loopback NFSv3 server written in Rust

For the MVP, a Drive is mounted on macOS by running an NFSv3 server inside the Rust client on localhost and mounting it with `mount_nfs`. This keeps the client in a single language, works on older macOS releases, needs no kernel extension or System Settings approval, and has a working precedent (XetHub mounted multi-TB repos this way with the `nfsserve` crate). All mount code sits behind the `MountAdapter` interface so the backend can be swapped later.

## Considered Options

- **macFUSE**: rejected. It is a kernel extension, so on Apple Silicon the user must reboot into Recovery and lower boot security.
- **File Provider**: rejected. It keeps a decrypted on-disk replica, which breaks zero-disk, and it only mounts under `~/Library/CloudStorage/`.
- **FSKit**: deferred, and the long-term target. It needs a Swift app extension bridged to the Rust core, macOS 26 or later for filesystems that aren't backed by a disk, and the user must enable the extension in System Settings.

## Consequences

macOS treats the Drive as a network volume. The server has to work around the client's locking (mount with `locallocks`, since `nfsserve` has no lock manager), its extended-attribute traffic and `.DS_Store` writes, and its "server not responding" state. In the spike, macOS never set that state for a stall of 8 s or less.

## Spike findings (issue #1)

The Phase 0 spike ([`spikes/nfs-mount/`](../../spikes/nfs-mount/README.md)) gave a conditional go on macOS 26.5 (Apple Silicon): a normal user can mount and unmount with no password, no System Settings approval and no third-party kext. macOS 14 and 15 were not tested. The spike changes the mount design as follows:

- **Mount with `rsize=1048576,wsize=262144`, not `rwsize=1048576`.** With 512 KiB or 1 MiB writes, a WRITE reply of 30 ms or more makes the macOS client stop sending writes for 20–30 s at a time. Pending backpressure relies on delayed WRITE replies, so the write size must stay at or below 256 KiB. Keep `locallocks` and `hard`.
- **The `MountAdapter` overrides FSINFO** to advertise a 1 MiB preferred read size. `nfsserve`'s default (124 KiB) caps reads at 124 KiB whatever the mount options say.
- **Stall budget: stay well under 8 s per reply.** No stall of 8 s or less was flagged; the earliest flag came at 8.4 s, from 1–4 runs per delay. The SPEC's 4 s Chunk fetch timeout and 2 s WRITE hold fit inside it.

It also found a product consequence that no mount option avoided: **every app except Finder asks once for network-volume access** (a macOS privacy prompt), and its file calls block until the user answers. The mount itself needs no approval, but the SPEC §9 "no prompts" target is not met for apps, and onboarding must explain the prompt. SPEC §6 and §5.4 still carry the old mount options and timing and need the same updates.
