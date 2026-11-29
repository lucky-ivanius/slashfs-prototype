# Linux mounts with FUSE through `fuser`, without libfuse

An Agent's Linux sandbox mounts a Drive with FUSE 3. The `slashfs-fuse` crate answers the kernel's FUSE requests from the same `DriveView` the macOS NFS server serves, through the `fuser` crate with no features. `fuser` then speaks the FUSE protocol itself and links no libfuse: as root with `CAP_SYS_ADMIN`, as in most sandboxes, it mounts with mount(2), and as any other user through the setuid `fusermount3` from the fuse3 package. So the published CLI is one static musl binary per architecture, which runs on any distribution, and `slashfs-client`'s Linux `MountAdapter` wraps the crate as the macOS one wraps `slashfs-nfs`.

## Considered Options

- **`fuser` linked against libfuse3**: rejected. The binary would need libfuse3 at run time, so it could not be static, and libfuse adds nothing here: the low-level protocol is all a Drive needs.
- **The `fuse3` or `polyfuse` crates (async)**: rejected. View calls block, by design, for up to their 4 s deadline. `fuser` runs requests on a pool of threads, 16 here, so a call waiting on 0G holds up none of the others, with no async runtime in between. `fuser` is also the most used of the three.
- **The loopback NFS server, mounted with the kernel's NFS client**: rejected. Mounting NFS needs root and `nfs-common` in the sandbox, and FUSE is what sandboxes offer (SPEC §10).

## Consequences

- A user other than root needs `fusermount3`. Root needs `CAP_SYS_ADMIN`, and in Docker also the device, and, on a host with AppArmor, a profile that allows the mount. Before it signs in, `slashfs mount` checks for `/dev/fuse`, and a refused mount is reported as such, so the CLI says what is missing instead of failing with a bare `EPERM`.
- A mount's source is `slashfs-<tag>`. Its type is `fuse.slashfs` through `fusermount3` but plain `fuse` through mount(2), so a Drive is found in `/proc/self/mountinfo` by its source.
- The kernel keeps no file open on the file system's behalf, and the view drops a node once it is removed. A file removed or replaced by a rename while it is open would then fail with `ESTALE`. So the adapter moves it to a hidden `.fuse_hidden<node>` name in the Drive's root, leaves it out of the root's listing, and removes it when its last handle closes, as libfuse's high-level API does. If a Commit runs meanwhile, the Commit carries it, as the Mac's Commits carry the NFS client's `.nfs` files. One left by a mount that was killed stays in the Drive, and is listed.
- The kernel caches what it read of a file, and a file kept open never asks again unless told to. So the adapter asks the kernel for `auto_inval_data`: once the 1 s attribute cache runs out, a file whose size or time changed, as Live Sync changes them when it follows another writer's Commit, has its cached pages dropped, and an open file reads the new version.
- Owners and modes are not kept, as on the Mac: every file belongs to the user who mounted the Drive, and `chmod` succeeds without effect. Drives hold no symlinks or hard links, so making one fails with `EPERM`; `git clone` notices and checks symlinks out as plain files.
- The `MountAdapter` trait needed no change, and the Linux code builds only on Linux. `cargo test` on a Mac does not build it, so CI has a Linux job that runs the workspace's checks and the real FUSE mounts.
