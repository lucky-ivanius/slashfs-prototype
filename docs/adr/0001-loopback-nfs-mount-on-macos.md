# macOS mounts through a loopback NFSv3 server written in Rust

For the MVP, a Drive is mounted on macOS by running an NFSv3 server inside the Rust client on localhost and mounting it with `mount_nfs`. This keeps the client in a single language, works on older macOS releases, needs no kernel extension or System Settings approval, and has a working precedent (XetHub mounted multi-TB repos this way with the `nfsserve` crate). All mount code sits behind the `MountAdapter` interface so the backend can be swapped later.

## Considered Options

- **macFUSE**: rejected. It is a kernel extension, so on Apple Silicon the user must reboot into Recovery and lower boot security.
- **File Provider**: rejected. It keeps a decrypted on-disk replica, which breaks zero-disk, and it only mounts under `~/Library/CloudStorage/`.
- **FSKit**: deferred, and the long-term target. It needs a Swift app extension bridged to the Rust core, macOS 26 or later for filesystems that aren't backed by a disk, and the user must enable the extension in System Settings.

## Consequences

macOS treats the Drive as a network volume. The server has to work around the client's locking (mount with `locallocks`, since `nfsserve` has no lock manager), its extended-attribute traffic and `.DS_Store` writes, and its "server not responding" dialog, which appears when replies stall for roughly 5 seconds.
