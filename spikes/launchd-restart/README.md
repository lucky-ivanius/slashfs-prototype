# Spike: launchd keeps the menu bar app running (issues #54 and #90)

Throwaway code. It answers the open risk in
[ADR-0013](../../docs/adr/0013-macos-app-runs-the-client-in-process.md): can an
`SMAppService.agent` job run the menu bar app itself, restart it after a crash but not after
Quit, keep a Finder-opened copy from running twice, and get the app through logout?

Issue #90 extends it: when the app stops a logout, restart or shut down with
`terminateCancel`, does the session stay whole long enough to upload through
`rustls-platform-verifier`? See [5. Stopping the logout](#5-stopping-the-logout-issue-90).
#54's code, which held the logout with `terminateLater`, is in this branch's history before
the #90 commit.

## Test setup

- MacBook with Apple Silicon (arm64), **macOS 27.2.1 (26B131)**, Xcode 27.2, Swift 6.4.2.
- `LaunchdSpike.app`: a SwiftUI `MenuBarExtra` app with `LSUIElement`, signed ad hoc (this Mac has
  no Developer ID identity), installed in `~/Applications`.
- The app registers `Contents/Library/LaunchAgents/com.slashfs.spike.launchd.plist` with
  `SMAppService.agent(plistName:)`. The plist uses `BundleProgram`, `RunAtLoad`,
  `KeepAlive = {SuccessfulExit: false}`, `ProcessType = Interactive`,
  `LimitLoadToSessionType = Aqua` and, from the SIGTERM test on, `ExitTimeOut = 60`.
- The app tells a launchd start from any other start by `XPC_SERVICE_NAME`: launchd sets it to the
  job label, LaunchServices sets it to `application.<bundle id>.<n>.<n>`.

## Files

| File | Purpose |
| :-- | :-- |
| `Sources/main.swift` | The app. Logs every start, signal, quit Apple Event (with its reason and sender) and workspace notification to `~/Library/Logs/slashfs-launchd-spike.log`. A copy not started by launchd, with the job enabled, runs `launchctl kickstart` and exits 0. With its Pending flag on, it stops a logout, restart or shut down and probes the session (#90). |
| `Resources/` | `Info.plist`, the launchd plist, and the entitlements: the hardened runtime needs `com.apple.security.automation.apple-events` to send loginwindow the request again. |
| `build.sh` | Builds, signs ad hoc and installs at `$SPIKE_APP` (default `~/Applications/LaunchdSpike.app`). |
| `measure.sh` | Registers the job, sends signals and times the restart, sends Quit, opens the app from Finder, and reads the menu bar icon through Accessibility. For #90 it sets the Pending flag, sends a fake loginwindow Quit Apple Event, and prints the app's and the system's logs of a run. |

Run it: `./build.sh && ./measure.sh register`, then `./measure.sh signal KILL 15`,
`./measure.sh quit`, `./measure.sh finder` and so on. `SIGUSR1` makes the app `exit(1)`;
`SIGUSR2` makes it `abort()`.

`tls-probe/` is a small Rust binary bundled in the app. It makes one HTTPS request with
`reqwest` 0.13 and its `rustls` feature (what the Client uses today, which verifies with
`rustls-platform-verifier`), one with rustls and `rustls-platform-verifier` driven by hand,
and one with rustls and the Mozilla roots built in (`webpki-root-certs`).

## Verdict

**Go for `SMAppService.agent`**, with three changes to the design: set `ExitTimeOut` in the
job plist, check TLS certificates without `trustd`, and keep everything a Commit needs in
memory before logout. A Developer ID build still has to show that an update doesn't break the
job (see [Ad hoc signing](#ad-hoc-signing)).

## 1. The job runs the menu bar app

`SMAppService.agent(plistName:).register()` returns `enabled`, and launchd starts
`Contents/MacOS/LaunchdSpike` at once with `XPC_SERVICE_NAME` set to the job label. The menu bar
icon was on screen (Accessibility: `status menu` at 1470,3, 38×24) after every start: the first
one, 8 restarts and 3 logins. `sfltool dumpbtm` lists the job as enabled and allowed.

## 2. Restart after a crash, not after Quit

`measure.sh signal` polls every 50 ms, so "0.03 s" means within one poll.

| Ran for | How it ended | launchd's record | Restarted after |
| :-- | :-- | :-- | :-- |
| 73.5 s | `kill -9` | Killed: 9 | 0.03 s |
| 15.3 s, 15.1 s, 11.2 s | `kill -9` | Killed: 9 | 0.03 s |
| 3.6 s | `kill -9` | Killed: 9 | 7.03 s (10.6 s after it started) |
| 15.1 s | SIGABRT | Abort trap: 6 | 0.03 s |
| 15.1 s | `abort()` in the app | Abort trap: 6 | 0.03 s |
| 15.0 s | SIGSEGV | Segmentation fault: 11 | 0.03 s |
| 15.0 s | `exit(1)` | 1 | 0.03 s |
| 8.9 s | Quit Apple Event | 0 | not within 30 s |
| 41.8 s | Quit from the menu | 0 | not within 15 s |

launchd restarts a job at once if it ran at least 10 s, and otherwise 10 s after it started
(`minimum runtime = 10`), so the issue's "about 10 s" is the worst case. An app that crashes
during startup restarts every 10 s for as long as it keeps crashing. Any non-zero exit
restarts it, so every deliberate stop must exit 0.

## 3. A copy opened from Finder

- **Job running:** LaunchServices sends the open to the running copy
  (`applicationShouldHandleReopen`). No second process appeared within 8 s.
- **Job stopped (after Quit):** the copy Finder starts has `XPC_SERVICE_NAME =
  application.com.slashfs.spike.launchd.…`, sees the job `enabled`, runs `launchctl kickstart
  gui/501/com.slashfs.spike.launchd` and exits 0, 70 ms after it started. The job's copy
  started 14 ms later. After 8 s one copy ran.

The handing-off copy must decide before it touches the Keychain, the mounts or the lease,
since it briefly runs next to the job.

## 4. Logout

Three logouts, with the app holding off quitting for 90 s. No dialog appeared and the login
window came up at once each time, because loginwindow does not wait for a menu bar app.

| | Run 1 | Run 2 | Run 3 |
| :-- | :-- | :-- | :-- |
| `NSWorkspace.willPowerOffNotification` | 0 | 0 | 0 |
| Quit Apple Event from loginwindow, reason `rlgo` (kAEReallyLogOut) | +0.03 s | +0.10 s | +0.05 s |
| SIGTERM sent by launchd | +2.8 s | +1.9 s | +1.9 s |
| SIGKILL by launchd | +62.8 s | +61.9 s | +62.0 s |

- **Order:** the Apple Event comes first, SIGTERM about 2–3 s later, SIGKILL `ExitTimeOut`
  after SIGTERM. The default `ExitTimeOut` is 5 s; with 60 in the plist (runs 1–3), launchd
  waited exactly 60.0 s. In run 3 the app's SIGTERM handler, on the main queue, logged the
  signal 2.3 s after launchd sent it.
- **What works during the hold** (runs 2 and 3, checked every 0.5 s or 5 s): the main thread
  answers every 0.5 s until the kill; DNS and TCP work; a Keychain read (legacy login
  keychain) works; HTTPS with rustls and built-in roots works (128–198 ms).
- **What fails:** every HTTPS request whose certificate check goes through macOS. URLSession
  fails with -1202, and `rustls-platform-verifier` with `OSStatus -26276`, from the first
  check at +5 s to the end. The app can no longer look up the per-user `trustd`
  (`com.apple.trustd.agent`: "failed to do a bootstrap look-up", "Failed to talk to trustd
  after 4 attempts").
- **The next login waits for the job.** In run 3 the password was accepted at 04:49:25, and
  the new session only went on at 04:50:21, 0.1 s after launchd removed the killed job: a 56 s
  wait. The new session can't start until the old one's launchd domain is gone, and that waits
  for the job to exit. Every second the app spends Committing at logout delays the next login
  of the same user by as much.
- **Login:** launchd started the app again at the next login each time, with the icon.

Not tested: shutdown and restart (loginwindow should send the reason `shut` or `rest`; the
app treats all of them alike), and the data protection keychain, which needs a provisioning
profile. The data protection keychain is served by another per-user daemon, so it may stop
answering at logout just as `trustd` does.

## Ad hoc signing

`SMAppService` records the bundle's code-signing hash when it registers the job (`LWCR` in
`launchctl print`). After a rebuild, launchd refused to start the job: "Launch Constraint
Violation", exit reason `OS_REASON_CODESIGNING`. Unregistering and registering again did not
fix it, nor did a new install path on its own. Two things did: running `lsregister -f` on the
new bundle and opening it once, or registering while the new copy was running. A Sparkle
update replaces the binary in the same way.

For #90, after a rebuild, `lsregister -f` and opening the bundle did not help (the job then
exited 78, `EX_CONFIG`), but `./measure.sh unregister` and `./measure.sh register`, run from
the new binary, did. This Mac has no Developer ID identity, so whether
a Developer ID build, matched by team ID and not by hash, avoids this is untested.

## 5. Stopping the logout (issue #90)

### What the spike does

The menu's **Pending** toggle stands in for a Drive with something Pending; the icon shows
`externaldrive.badge.exclamationmark` while it is on. With Pending on, a Quit Apple Event with
a logout, restart or shut down reason gets `terminateCancel`, and the app logs, measured from
that moment (`t+`):

1. A TLS request at once and every 5 s for 60 s: URLSession (a new ephemeral session each
   time, so no connection or TLS session carries over) and `tls-probe` (`reqwest`,
   `platform`, `bundled`), plus a legacy keychain read.
2. Every signal. SIGTERM is logged and ignored, so a SIGKILL shows as the end of the
   heartbeat, which logs every second, with whether the main thread still runs, until t+90 s.
3. At t+62 s it turns Pending off and sends loginwindow the same request without its dialog
   (`rlgo`, `rest` or `shut`), addressed by the system process's serial number as Technical
   Q&A QA1134 does. It logs the Automation permission status beforehand
   (`AEDeterminePermissionToAutomateTarget`, without a prompt: 0 allowed, -1743 denied, -1744
   would ask), and how long the send took, which shows whether a prompt waited for the user.
   The new Quit Apple Event finds nothing Pending and terminates at once.
4. The windows other processes show at +0.5, 1, 2, 5, 10 and 30 s, against those on screen
   when the request came. Without Screen Recording permission the names are empty, but the
   owner and size tell a loginwindow alert apart.

A second request during the wait joins it, and the latest wins. With Pending off, every quit
terminates at once, as the app does with nothing to upload.

`defaults write com.slashfs.spike.launchd WaitSeconds -int 20` shortens the wait, and
`DryRun -bool true` logs instead of sending the request again. `./measure.sh fake-logout
[rlgo|rest|shut]` sends the app the Quit Apple Event loginwindow would, which tries
everything but the real session end.

### Running it

```sh
./build.sh
./measure.sh unregister; ./measure.sh register   # after every rebuild, see Ad hoc signing
./measure.sh pending on                            # or the menu's Pending toggle
```

Then log out, restart or shut down from the Apple menu. After 62 s the Mac does it by itself
if the resend works. Afterwards, `./measure.sh wait-log` prints the app's log of the last
stopped request, and `./measure.sh system-log 15` what launchd and loginwindow logged.

The dry run (`fake-logout` with `WaitSeconds 20` and `DryRun`) shows the flow works in a
whole session: Pending off exits at once, Pending on stops the request, a second request
joins, SIGTERM is ignored, and the resend fires after the wait. Every TLS check passes there,
as expected. The Automation status for loginwindow is -1744 before any run, so macOS would
ask.

Two findings from building it:

- **The probe's keychain item.** A legacy keychain item trusts only the build that wrote it.
  After a rebuild, the read raised a SecurityAgent prompt and blocked the main thread, which
  then answered no Apple Event. `build.sh` now deletes the item. The real app keeps its
  session in the data protection keychain, which has no such prompt.
- **Addressing the app by bundle ID.** With two bundles of one ID registered (`build/` and
  `~/Applications`), an Apple Event addressed by bundle ID timed out (-1712) without reaching
  the running copy. By pid it arrives. The resend therefore addresses loginwindow by process
  serial number first, and by bundle ID only if that finds no process.

### Results

To be filled in from the runs.
