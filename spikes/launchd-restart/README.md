# Spike: launchd keeps the menu bar app running (issue #54), and stopping the logout (issue #90)

Throwaway code. It answers the open risk in
[ADR-0013](../../docs/adr/0013-macos-app-runs-the-client-in-process.md): can an
`SMAppService.agent` job run the menu bar app itself, restart it after a crash but not after
Quit, keep a Finder-opened copy from running twice, and get the app through logout?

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
| `Sources/main.swift` | The app. Logs every start, signal, quit Apple Event (with its reason and sender) and workspace notification to `~/Library/Logs/slashfs-stop-logout-spike.log` (#54's runs: `slashfs-launchd-spike.log`). A copy not started by launchd, with the job enabled, runs `launchctl kickstart` and exits 0. For #90 it can stop a logout, restart or shut down; see [Stopping the logout](#stopping-the-logout-issue-90). |
| `Resources/` | `Info.plist`, the entitlements (sending Apple Events under the hardened runtime) and the launchd plist. |
| `build.sh` | Builds, signs ad hoc and installs at `$SPIKE_APP` (default `~/Applications/LaunchdSpike.app`). |
| `measure.sh` | Registers the job (`reregister` after a rebuild), sends signals and times the restart, sends Quit, opens the app from Finder, reads the menu bar icon through Accessibility, and sets the #90 options (`pending`, `dock`, `mark`). |

Run it: `./build.sh && ./measure.sh register`, then `./measure.sh signal KILL 15`,
`./measure.sh quit`, `./measure.sh finder` and so on. `SIGUSR1` makes the app `exit(1)`;
`SIGUSR2` makes it `abort()`.

`tls-probe/` is a small Rust binary bundled in the app. It makes one HTTPS request with each of:
reqwest 0.13 with its `rustls` feature, as the Client builds it (#90); rustls with
`rustls-platform-verifier`, which that feature uses; and rustls with the Mozilla roots built in
(`webpki-root-certs`).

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
update replaces the binary in the same way. This Mac has no Developer ID identity, so whether
a Developer ID build, matched by team ID and not by hash, avoids this is untested.

## Stopping the logout (issue #90)

The question: when the app answers loginwindow's Quit Apple Event with `.terminateCancel`, does
the session stay whole long enough to upload through `rustls-platform-verifier`? The verdict
table is in #90.

### What the app does

With `Pending` on, a Quit Apple Event with any of the six reasons (`logo`, `rlgo`, `rrst`,
`rest`, `rsdn`, `shut`) gets `.terminateCancel`, and the app opens a wait window ("Uploading
before logging out" / "…restarting" / "…shutting down"). From the cancel on it logs, with `t+`
counted from the cancel:

- `alive` every 1 s from a background queue, and `main ok` when the main queue runs the same tick.
- `probe` every 5 s from t+0 to t+60: URLSession, and `tls-probe` (`reqwest`, `platform`,
  `bundled`).
- `signal SIGTERM`, which the app ignores during the wait, so the last `alive` line bounds
  launchd's SIGKILL.
- `windows`: the on-screen windows of other processes at t+0.5, 2, 5 and 15 s (owner and layer;
  titles need Screen Recording permission).
- At t+60 (`ResendAfterSeconds`), `resend`: it sends the same Apple Event (class `aevt`, the
  reason as event ID) to the quit's sender, loginwindow, and logs the Automation (TCC) status
  from `AEDeterminePermissionToAutomateTarget` before and after. From then on every quit and
  SIGTERM ends the app with exit 0. The window's "Send It Again Now" does the same at once.

With `Pending` off, every quit terminates at once, as the real app does with nothing Pending.
`DockIconWhilePending` makes the app a regular app with a Dock icon while `Pending` is on, for
a second set of runs if loginwindow ignores a menu bar app's cancel.

### Running it

```sh
cd spikes/launchd-restart
./build.sh && ./measure.sh reregister   # after every rebuild
./measure.sh pending on
```

Then, for each run:

1. Save your work. loginwindow asks every app to quit, and the apps that quit before the spike
   cancels stay quit.
2. `./measure.sh mark "logout 1"` (or `restart 2`, `shut down 3`).
3. Apple menu > Log Out / Restart / Shut Down, and confirm.
4. Note what macOS shows, and whether a prompt asks to let LaunchdSpike control loginwindow.
5. Wait for the wait window to send the request again at t+60 (about a minute).
6. Log in again (power on first after a shut down). The job starts with `Pending` still on.

`./measure.sh pending off` when done. The log is `~/Library/Logs/slashfs-stop-logout-spike.log`.

### Verdict (#90)

**B for logout and restart: keep `rustls-platform-verifier`, and stop the request while
something is Pending.** While the app holds the request, trustd answers (URLSession, reqwest
0.13 and the platform verifier passed every check for 60 s), and launchd sends no signal. Shut
down was not run; it is assumed to behave like logout and restart, which share loginwindow's
code path (`rsdn`/`shut` use the same `INTERRUPT_USER_CANCELED_*_SHUTDOWN_STANDARD` alert).

Two changes to the design agreed in #90:

- **The app must be a regular app while something is Pending.** loginwindow asks `LSUIElement`
  apps only after the point of no return and doesn't wait for their answer (logout 1). With
  `.regular` activation policy (Dock icon) it asks the app with the other regular apps and
  waits (logouts 2 and 3, restart 1).
- **Once nothing is Pending, the app quits; it doesn't send the request again.** The stopped
  request stays in flight in loginwindow, which carries on 4 to 25 ms after the app exits
  (logout 3, restart 1). Sending the request again is rejected while it is in flight ("already
  in flight … still waiting on: LaunchdSpike", logout 2). No Automation prompt appeared; the
  status stayed -1744.

What macOS shows: loginwindow's own alert, "“LaunchdSpike” interrupted logout." / "To continue
logging out, quit “LaunchdSpike”." (or "…restart." / "To continue restarting…"), with Try
Again. Try Again asks the app to quit again; while Pending, it cancels again. loginwindow's
45 s "failed to quit" timer fires but changes nothing while the alert is open. Apps after the
app in loginwindow's list are asked only once it quits, so they may stay open during the wait.

Unexplained: at 00:30:21, 50 min after restart 1, the job got a SIGTERM not sent by launchd and
with no Apple Event before it, and exited 0. Not reproduced.

### Results

#### Logout 1: menu bar app (`LSUIElement`), 2026-11-23 22:53

loginwindow ignored the cancel. Its own log (`log show`, `com.apple.loginwindow.logging`)
shows why. loginwindow quits apps in phases, and it asks UI element apps only after the
logout's point of no return:

| loginwindow, 22:53:30 | |
| :-- | :-- |
| .343 | `AllGUIAppsQuit` (regular apps asked and gone) |
| .427 | `FinderQuit`, then `PointOfNoReturn` |
| .433 | `StartUIElementsQuit`: "Could not kill LaunchdSpike, sending a quit event" at .455 |
| .460 | `StartDockQuit`, 5 ms later, without waiting for a reply |
| .974 | `LogoutComplete` |

The app (t+ from its `terminateCancel` at 22:53:30.560):

- t+0.0: Quit Apple Event `rlgo` from loginwindow; `terminateCancel`.
- t+0.3 to t+0.5: URLSession, `reqwest`, `platform` and `bundled` all succeed (trustd still up).
- t+0.5 and t+2.0: only loginwindow's own window on screen. Nothing asked the user.
- t+2.1: WindowServer session gone (SkyLight "Detaching application from window server");
  launchd sends SIGTERM in the same millisecond (`removing active service`).
- t+3.0: AppKit logs "detected session port death, waiting for session termination..." and
  the process exits 0 ("exited due to exit(0) during logout"). The app's SIGTERM handler, on
  the main queue, never ran, and the resend never happened.
- The next session's job started 9 s after the cancel.

So a menu bar app cannot stop a logout. The next runs use `./measure.sh dock on`: with
`Pending` on, the app switches to `.regular`, and LaunchServices then lists it as
`type="Foreground"` (`lsappinfo`), the kind loginwindow asks before the point of no return.

#### Logout 2: regular app (Dock icon), 2026-11-23 23:00

**The logout stopped.** With `DockIconWhilePending` on, LaunchServices lists the app as
`Foreground`, and loginwindow asks it in the regular-app phase (`StartGUIAppsQuit`), before the
point of no return. loginwindow quit T3 Code first (it was earlier in the list), then asked the
spike.

| t+ (cancel at 23:00:28.361) | |
| :-- | :-- |
| 0.0 | Quit Apple Event `rlgo` from loginwindow; `terminateCancel`. loginwindow: "recieved a kAEAnswer event with a userCanceledErr. logoutPhase = 4". |
| 0.0 | loginwindow shows its alert, a window at layer 1000: **"“LaunchdSpike” interrupted logout." / "To continue logging out, quit “LaunchdSpike”."** with a Try Again button. It logs "set ok to logout to NO (ui is showing so require acknowledgement)". |
| 0.0 to 20.0 | Every check, every 5 s, succeeds: URLSession, `reqwest`, `platform` and `bundled`. trustd answers. The main queue answers every second. |
| 10.7 | The user clicked Try Again. loginwindow sent `rlgo` again; the app joined the wait and cancelled again. The same alert came back. |
| 15.0 | "Send It Again Now": the app sent `aevt/rlgo` to loginwindow. Automation status -1744 (would ask) before and after, yet the send returned at once and **no prompt appeared**. loginwindow received it ("Received a kAEReallyLogOut") and **rejected it**: "already in flight: Logout … still waiting on: LaunchdSpike", and showed its "already logging out" alert. |
| 22.5 | The user clicked Try Again. loginwindow sent `rlgo`; the app, released, replied `terminateNow` and exited 0. The logout went on. |

- No SIGTERM and no SIGKILL during the whole 22 s wait: launchd sends SIGTERM only once
  loginwindow passes the point of no return, and a stopped logout never gets there.
- The stopped logout stays in flight in loginwindow, waiting on the app. Sending the request
  again doesn't work while it is in flight. What ends it is the app quitting when loginwindow
  asks again (Try Again).
- Open after this run: whether the logout goes on by itself if the app quits while the alert
  is up, without Try Again. The next run tests that: `FinishBy = quit` (now the default) makes
  the app quit by itself at t+60.

#### Logout 3: regular app, quits by itself, 2026-11-23 23:15

No clicks after Log Out. The app stopped the logout and quit by itself at t+60 (`FinishBy =
quit`). **The logout went on by itself.**

| t+ (cancel at 23:15:57.924) | |
| :-- | :-- |
| 0.0 | `rlgo` from loginwindow; `terminateCancel`. loginwindow had asked LaunchdSpike first, ahead of Brave and T3 Code, which stayed open. The same "interrupted logout" alert, at layer 1000. |
| 0.0 to 60.0 | All 13 rounds of checks succeed: URLSession, `reqwest`, `platform`, `bundled`. |
| 45.0 | loginwindow's own 45 s termination timer fires: "Application failed to quit". It tries to show its alert again, finds one open and ignores it. Nothing else changes, and no signal comes. |
| 60.1 | The app quits by itself, exit 0. 25 ms later loginwindow logs "App:LaunchdSpike quit … calling quitNextApp", and asks Brave and T3 Code to quit. |
| 65.1 | `AllGUIAppsQuit`, `PointOfNoReturn`, and the logout completes. The alert went away on its own. |

So the real app needs no resend after a logout: once nothing is Pending, it quits, and the
stopped logout carries on. The apps after it in loginwindow's list are asked only then.

#### Restart 1: regular app, quits by itself, 2026-11-23 23:38

The same as logout 3, with `rest`. **The restart stopped, and went on by itself once the app
quit.**

| t+ (cancel at 23:38:08.758) | |
| :-- | :-- |
| 0.0 | `rest` from loginwindow, which asked LaunchdSpike after T3 Code; `terminateCancel`. Alert: **"“LaunchdSpike” interrupted restart." / "To continue restarting, quit “LaunchdSpike”."** |
| 0.0 to 60.0 | All 13 rounds of checks succeed: URLSession, `reqwest`, `platform`, `bundled`. |
| 45.0 | loginwindow's 45 s timer: "Application failed to quit", ignored as the alert is open. No signal. |
| 60.1 | The app quits by itself. 4 ms later loginwindow goes on: `AllGUIAppsQuit` at +0.1 s, `PointOfNoReturn` at +0.2 s, and the Mac restarts. |
| after | The job started again at the next login, 23:40:15. |
