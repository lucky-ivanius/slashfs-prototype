# Spike: loopback NFS mount on macOS (issue #1)

Throwaway code. It answers one question for [ADR-0001](../../docs/adr/0001-loopback-nfs-mount-on-macos.md):
can the proofs client mount a Drive on macOS through a loopback NFSv3 server written in Rust,
with no root, no prompts and no kernel extension?

**Verdict: conditional go.** On macOS 26.5 a normal user can mount and unmount with no password,
no System Settings visit and no kext, and Finder works. The mount design needs three changes (see
[Changes for ADR-0001](#changes-for-adr-0001)). The SPEC §9 target ("no prompts") is not met as
written: every app other than Finder shows a one-time network-volume privacy prompt (section 1).
macOS 14 and 15 are untested.

## Test setup

- MacBook with Apple Silicon (arm64), 8 GiB RAM, **macOS 26.5.2 (25F84)**. Application firewall on.
- **macOS 14 and 15: untested.** This Mac has no VM tooling (UTM, Tart, Parallels) to run them.
- `nfsserve` 0.11.0, Rust 1.94.1. The server is an in-memory filesystem (`src/main.rs`) bound to
  `127.0.0.1:11111`, run as the logged-in user (uid 501).
- Mount command, with the options SPEC §6 listed before this spike:
  `mount_nfs -o vers=3,tcp,port=11111,mountport=11111,locallocks,rwsize=1048576,hard localhost:/ ~/Proofs/spike`

## Files

| File | Purpose |
| :-- | :-- |
| `src/main.rs` | In-memory `NFSFileSystem`. Logs every call, delays replies from a control file, and can release WRITE replies at a fixed rate. |
| `spike.sh` | Mount and unmount with the pre-spike SPEC §6 options. |
| `probe.sh` | Runs a command with a reply delay in force, and samples `nfsstat -m` and on-screen windows every 250 ms. |
| `locktest.pl` | Takes `flock`, `fcntl(F_SETLK)` and `O_EXLOCK` locks on a file. |
| `windows.swift` | Lists on-screen window owners. Needs no Screen Recording grant. |

Run it:

1. `cargo build --release && swiftc -O windows.swift -o target/windows`
2. `target/release/nfs-mount-spike 11111 /tmp/nfs-spike-delay 2>>/tmp/nfs-spike.log`. Set
   `SPIKE_RTPREF=1048576` to advertise 1 MiB reads (section 5); the default is `nfsserve`'s 124 KiB.
3. `./spike.sh mount`. It uses the pre-spike options as tested, not the recommended ones.
4. Write `write 2000`, `* 6000` or `writerate 8388608` into `/tmp/nfs-spike-delay` to delay
   replies, or run `./probe.sh 'write 2000' dd if=/dev/zero of=$HOME/Proofs/spike/w.bin bs=1m count=64`.

## 1. Mount and unmount as a normal user

| Check | Result |
| :-- | :-- |
| Mount as uid 501 | Works. 33–154 ms over 7 mounts. `mount` shows `nodev, nosuid, mounted by luckyivanius`. |
| Unmount (`umount`) as uid 501 | Works. 37–75 ms over 5 unmounts. |
| Password prompt | None. |
| System Settings approval | None. |
| Kernel extension | None added. The only NFS kext is Apple's built-in `com.apple.filesystems.nfs`, loaded on demand. `kmutil showloaded` lists no third-party kexts. |
| Firewall prompt | None. The server binds to `127.0.0.1` only. |
| Server process dies while mounted | Calls on the mount block (it is `hard`). `umount -f` as the user takes 1 s, and the blocked calls fail with `EIO`. |

**One prompt does appear: the per-app network-volume privacy prompt.** macOS treats the mount as
a network volume (TCC service `kTCCServiceSystemPolicyNetworkVolumes`). The first time a process
touches the Drive, macOS asks whether its responsible app may "access files on a network volume".
The call blocks until the user answers. The user answers in the dialog itself, so no trip to
System Settings is needed. It is not a mount prompt and does not stop the mount, but it does
break "no prompts" for apps.

Here, the first `ls` from T3 Code blocked from 17:17:59 until the user allowed it at 17:20:12
(2 min 13 s; `tccd` logged `AUTHREQ_PROMPTING`, then `authReason=2`, user consent). Raycast's
file indexer got the same prompt. Finder and TextEdit (opened from Finder) were never prompted.
The grant persists per app. I found no mount option that avoids the prompt. Apple documents
network-volume consent since macOS 10.15, so macOS 14 and 15 probably prompt too (untested).

## 2. Finder

All steps were driven through Finder with AppleScript.

| Action | Result | Server calls |
| :-- | :-- | :-- |
| List (open a Finder window) | Works | READDIR. Finder then creates `.DS_Store` (CREATE exclusive, 6148 B) and `._.DS_Store` (4096 B). |
| Open `hello.txt` | Opens in TextEdit with the right text | LOOKUP and READ only. Nothing written. |
| Copy 3 files in (8 MiB random, a plain file, a file with a Finder tag and a custom xattr) | 1.4 s. SHA-1 of the 8 MiB file matches. Both xattrs survive (`ls -l@`). | Each file gets a `._<name>` AppleDouble file. Finder creates it, writes 4096 B, removes it and creates it again during one copy. Plain files get one too, because macOS adds `com.apple.provenance`. |
| Rename | Works | Two RENAMEs: the file and its `._` file. |
| Delete | Removed at once, no Trash | Finder looks up `.Trashes` (missing), then two REMOVEs: the file and its `._` file. |
| Copy 64 MiB while WRITE replies drain at 8 MiB/s | Finder shows its progress window and finishes. Checksum matches. | See section 4. |

Names macOS looked up and did not find: `._.` (15 times), `.DS_Store`, `DCIM`,
`.metadata_never_index`, `.metadata_never_index_unless_rootfs`, `.metadata_direct_scope_only`,
`.Spotlight-V100`, `.ql_disablethumbnails`, `.ql_disablecache`, `.hidden`, `.Trashes`. Raycast's
indexer also looked up `CACHEDIR.TAG`, `.gitignore`, `.ignore`, `.rayignore` and `.git`.

A Quick Look preview of a 33-byte file sent 9 READs covering bytes 0–1 MiB (8 × 124 KiB + 32 KiB).
Eight of them were past end of file. The server must answer past-EOF reads without fetching
anything.

### Locks

| Mount | `flock` | `fcntl(F_SETLK)` | `open(O_EXLOCK)` | Lock RPCs at the server |
| :-- | :-- | :-- | :-- | :-- |
| `locallocks` | ok, 0 ms | ok, 0 ms | ok, 0 ms | none |
| default (no `locallocks`) | blocked for more than 45 s, killed | not reached | not reached | none. launchd started `rpc.lockd`, which looks for an NLM service that `nfsserve` does not have. |

With `locallocks` every lock stays in the macOS kernel, so the server cannot see the lock calls
Finder and other apps make. **Which locks Finder and TextEdit take was not recorded.** That needs
`sudo fs_usage` or `dtrace`, which I did not run because they need an admin password.
`locallocks` is required either way.

## 3. How long a reply can stall before macOS reports the server down

Method: delay one LOOKUP (a `stat` of a missing name) and poll `nfsstat -m` every 250 ms for
`Status flags: 0x2,not responding`. KernelEventAgent logs events at the same moments.

| Delay | Runs on a fresh mount | Flagged "not responding" |
| :-- | :-- | :-- |
| 6 s | 1 | never |
| 7 s | 2 | never |
| 8 s | 4 | never |
| 9 s | 2 | at 8.5 s and 8.8 s |
| 10 s | 1 | never |
| 11 s | 1 | at 8.7 s |
| 12 s | 1 | at 8.4 s |
| 15 s | 1 | at 14.1 s |

On a mount that had already served many requests, stalls of 3–16 s were never flagged (16 runs).
Longer stalls there were flagged at 9.6 s (40 s stall) and 19.0 s (60 s stall).

**No stall of 8 s or less was ever flagged; the earliest flag was at 8.4 s.** Longer stalls are
not always flagged, and when they are, the flag lands anywhere from 8.4 s to 19 s. The sample is
small (1–4 runs per delay), so treat 8 s as a ceiling to stay well under, not a safe target.
ADR-0001's "roughly 5 seconds" is too low.

Apple's client source explains the spread. `nfs_request_timer` in `nfs_socket.c` flags the mount
only after a request has timed out more than twice *and* `initialdowndelay` (5 s) has passed
since the last reply on the mount. Timeouts back off, so the flag lands later than 5 s. A reply
to *any* request resets the clock.

**The "Server connections interrupted" dialog: not confirmed.** During the 60 s stall a 261 × 163
window owned by `loginwindow` appeared, centred near the top of the screen, 33.4 s into the stall
(14 s after the flag). It stayed after the stall ended. No such window appeared in any stall of
16 s or less. I could not read its title without granting Screen Recording or Accessibility, so I
have not confirmed it is that dialog.

## 4. Delayed WRITE replies

### Does the writing app wait quietly?

Yes. With a fixed delay on every WRITE reply, `dd` of 64 MiB finished with exit 0 and the right
size at 1, 2, 4 and 7 s per reply. The mount was never flagged and no dialog appeared. `dd` sat in
uninterruptible wait (`U`) without errors.

Releasing WRITE replies one at a time at an upload rate (a full Pending buffer draining) also
worked. Individual replies were held up to 16 s without a flag, because other replies kept
arriving:

| wsize | Drain rate | Size | Time | Reply held p50 / max | Flagged |
| :-- | :-- | :-- | :-- | :-- | :-- |
| 256 KiB | 8 MiB/s | 64 MiB | 8.3 s | 2.0 s / 4.0 s | never |
| 256 KiB | 2 MiB/s | 32 MiB | 16.2 s | 8.0 s / 16.0 s | never |
| 1 MiB | 8 MiB/s | 64 MiB | 29.7 s | 1.9 s / 5.0 s | never |

### Problem: 1 MiB writes stall for about 30 s at a time

With `wsize` of 512 KiB or more, a WRITE reply delay of 30 ms or more makes the macOS client send
about 40 WRITEs, then send nothing for 20–30 s. During the gap both TCP queues on the connection
are empty and the server is idle, so the client holds the data. Writes resume in bursts on a
30 s cadence.

`dd` of 128 MiB with a 1 MiB wsize: 10 ms per reply took 0.35 s (no stall), 30 ms took 50.1 s and
50 ms took 60.3 s.

`dd` of 64 MiB with every WRITE reply delayed:

| wsize | 100 ms delay | 1 s delay |
| :-- | :-- | :-- |
| 32 KiB (default) | 1.9 s | 18.5 s |
| 64 KiB | 1.3 s | 9.4 s |
| 128 KiB | 0.65 s | 5.4 s |
| **256 KiB** | **0.67 s** | **3.4 s** |
| 512 KiB | 30.8 s | 24.7 s |
| 1 MiB | 29.6 s | 30.2 s |

Neither `dumbtimer` nor `timeo=50` changed it. The same thing happens through Finder: copying
64 MiB at an 8 MiB/s drain took 8.5 s with a 256 KiB wsize and 32.0 s with 1 MiB.

`rsize=1048576,wsize=262144` keeps 1 MiB reads and avoids the stall: 64 MiB took 0.65 s with a
100 ms delay, 3.4 s with a 1 s delay and 8.1 s at an 8 MiB/s drain.

## 5. Reads and `nfsserve`'s FSINFO

`nfsserve`'s default FSINFO advertises `rtpref` = 124 KiB. The client then reads in
126 976-byte pieces even with `rwsize=1048576` (`nfsstat -m` shows `rsize=126976`). Reading
64 MiB cold, with 500 ms per READ, took 16.7 s. Overriding `fsinfo` to advertise 1 MiB gave
`rsize=1048576` and 2.5 s.

Other `nfsserve` behaviour that matters:

- Each RPC runs in its own task, so one delayed reply does not block others on the connection.
- WRITE replies are `FILE_SYNC`, as SPEC §5.5 wants.
- There is no NLM (lock manager), so `locallocks` is required.
- A duplicate XID is dropped without a reply while it is in progress and for 60 s after.

## Changes for ADR-0001

Mount design:

1. **Mount options:** use `rsize=1048576,wsize=262144` instead of `rwsize=1048576`. Keep
   `locallocks` and `hard`. With 1 MiB writes, a WRITE reply of 30 ms or more stalls writers for
   up to 30 s, and Pending backpressure (SPEC §5.5) depends on delayed WRITE replies.
2. **Override `fsinfo`** in the `MountAdapter` to advertise `rtpref` = 1 MiB. Otherwise reads
   stay at 124 KiB. (All runs kept `nfsserve`'s `wtpref` of 1 MiB; the mount option alone set the
   write size.)
3. **Stall budget:** no stall of 8 s or less was flagged, against ADR-0001's "roughly 5 seconds".
   SPEC's 4 s Chunk fetch timeout and 2 s WRITE hold fit well inside it.

Product consequence, not a mount change:

4. **Network-volume privacy prompt:** every app other than Finder that opens the Drive asks the
   user once for network-volume access, and its file calls block until the user answers.
   Onboarding has to say so. Terminal apps, editors and agents will each ask once.

SPEC §6 (mount options), §5.4 item 7 ("server not responding" timing) and §9 are updated to match.
