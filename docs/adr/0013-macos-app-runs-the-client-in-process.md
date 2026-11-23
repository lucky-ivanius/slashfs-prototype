# The macOS app runs the Client in its own process; the CLI is internal

slashfs ships to users only as an app per platform. macOS comes first, as a SwiftUI menu bar app in `apps/macos/`. The app does not wrap the `slashfs` CLI. It links the Rust code directly and runs the Client, NFS server included, inside its own process. The CLI stays in the workspace for development and `scripts/galileo-smoke.sh`, and is never published.

To make this possible, the logic in `crates/cli` that is more than argument parsing moves into a new library crate, `crates/client` (`slashfs-client`): sign-in, the Keychain stores, Drive create, list and recover, mount and unmount, take-over, waiting for Pending on unmount, status, the lease holder ID kept across restarts, and the lost-Pending record. The CLI and the app are both thin front ends over it. `crates/ffi` (`slashfs-ffi`) exposes `slashfs-client` to Swift through UniFFI, as an Apple Silicon XCFramework. `slashfs-client` keeps every platform-specific piece behind a trait (secret storage, the mount adapter, mount at login, memory-pressure signals), so later Windows and Linux apps can reuse it and the FFI surface carries no macOS types.

## Considered Options

- **The app shells out to the CLI**: rejected. Two installs to keep in step, output parsing as an API, and a terminal tool's network-volume grant tied to its path (ADR-0001).
- **Swift talks only to `slashfs-core`**: rejected. The lease hand-over, Pending drain and sign-in rules would exist twice, in Rust and Swift, and drift.
- **A helper process in the app bundle hosts the mounts, and the UI talks to it over XPC**: rejected. It survives a UI crash, but users expect Quit to unmount their Drives, and it adds a second process and an XPC protocol.
- **UniFFI annotations directly on `slashfs-client`**: rejected. The CLI would pull in `uniffi`, and the UI needs its own API shape: async calls, status callbacks, and errors it can show.
- **Publishing the CLI next to the app**: rejected. Sharing one sign-in between them would force the CLI into an app-shaped bundle with a provisioning profile, since the data protection keychain's access groups need one.

## Consequences

- A crash of the app leaves a `hard` mount on a dead server, so file calls on the Drive hang. The app registers its own executable as an `SMAppService.agent` job with `KeepAlive = {SuccessfulExit: false}`: launchd starts it at login and again after a crash, but not after Quit. The restart force-unmounts first and claims the lease with the holder ID ADR-0012 keeps, under the app's own Keychain group. An app opened from Finder hands off to the launchd job and exits, so only one copy runs. The spike in issue #54 confirmed this; see Spike findings below. The `SMAppService.mainApp` fallback is not needed.
- Quit, Sign Out and Sparkle updates all unmount first and wait until nothing is Pending, with a "Quit Anyway" that discards it after a warning. While anything is Pending, logout, restart and shutdown wait in the same way; see Second spike below.
- The app keeps its secrets in the data protection keychain under its own access group, which needs a Developer ID provisioning profile. The CLI keeps the legacy keychain and its own sign-in, so on a developer's Mac the two never prompt each other.
- `slashfs agent` leaves the CLI. The app owns mounting at login.
- The network is fixed per build, as for the Relayer: Debug talks to Galileo as `com.slashfs.app.dev`, Release to mainnet as `com.slashfs.app`.

## Spike findings (issue #54)

The spike ([`spikes/launchd-restart/`](https://github.com/0verlabs/slashfs/tree/prototype/launchd-restart/spikes/launchd-restart), kept on the `prototype/launchd-restart` branch) ran a SwiftUI menu bar app as an `SMAppService.agent` job on macOS 27.2.1 (26B131), Apple Silicon, signed ad hoc.

- **The job runs the menu bar app.** launchd starts the app's own executable, and its menu bar icon shows after every start, restart and login.
- **Restarts.** After `kill -9`, `abort()`, SIGSEGV or `exit(1)`, launchd starts the app again at once (within 0.03 s) if it ran at least 10 s, and otherwise 10 s after it started. After Quit (exit 0) it does not. Every deliberate stop must therefore exit 0, and an app that crashes during startup restarts every 10 s.
- **Finder.** With the job running, LaunchServices sends a Finder open to the running copy, so no second process starts. With the job stopped, the copy Finder starts runs `launchctl kickstart` and exits 70 ms later. That copy must make this check before it touches the Keychain, the mounts or the lease.
- **Logout.** In three logouts, loginwindow first sent the Quit Apple Event with the reason `rlgo` (kAEReallyLogOut). launchd sent SIGTERM about 2–3 s later and SIGKILL `ExitTimeOut` after that. The default `ExitTimeOut` is 5 s; with 60 in the plist, launchd waited exactly 60 s. No dialog appeared, and the login window came up at once.
- **During logout the app can't check certificates through macOS.** The main thread, DNS, TCP and the legacy Keychain kept working for the whole hold. Every certificate check through macOS failed, because the app can no longer reach the per-user `trustd`. That covers URLSession and the `rustls-platform-verifier` that the Client's `reqwest` uses. rustls with built-in roots kept working. The second spike found that `trustd` keeps answering while the app stops the logout, instead of holding it with `terminateLater`.
- **The next login waits for the job.** The new session of the same user only went on 0.1 s after launchd killed the old job, 56 s after the password was accepted.

## Second spike: stopping the logout (issue #90)

The first spike only held a logout with `terminateLater`, and the session went away under the app. Issue #90 asked a different question: if the app stops the logout, does the session stay whole long enough to upload what is Pending through `rustls-platform-verifier`?

The same spike job got a Pending flag. With the flag on, the app replied `terminateCancel` to loginwindow's Quit Apple Event. From then on, every 5 s for 60 s, it made a TLS call through URLSession, through `reqwest` 0.13 with `rustls-platform-verifier`, and through rustls with built-in roots. It logged the results and any signal to a file outside the session's temporary folder. The setup was the same as the first spike's: macOS 27.2.1 (26B131), Apple Silicon, signed ad hoc. t+ counts from the cancel.

The spike ran 3 logouts and 1 restart. Restarts 2 and 3 and all shutdowns were not run. They are assumed to behave like logout, since loginwindow uses the same code path for logout, restart and shutdown.

- **A menu bar app can't stop a logout.** loginwindow asks `LSUIElement` apps only after its `PointOfNoReturn`, and moved on 5 ms after sending the quit, without waiting for the answer. At t+2.1 the WindowServer session went away, and launchd sent SIGTERM. At t+3.0 AppKit exited the app (logout 1).
- **A regular app can.** With the activation policy `.regular` (Dock icon), loginwindow asks the app with the other regular apps, before `PointOfNoReturn`, and waits for its answer (logouts 2 and 3, restart 1).
- **While the request is stopped, the session stays whole.** Every TLS call passed for as long as the app held the request, up to 60 s, and no signal came. launchd sends SIGTERM only once loginwindow passes `PointOfNoReturn`, which a stopped request never reaches.
- **Once the app quits, the request goes on by itself.** loginwindow keeps the stopped request in flight and carried on 4 to 25 ms after the app exited (logout 3, restart 1). Sending the request again doesn't work: loginwindow rejected it with "already in flight … still waiting on: LaunchdSpike" (logout 2). No Automation prompt appeared.
- **macOS shows its own alert.** It reads "“LaunchdSpike” interrupted logout." and "To continue logging out, quit “LaunchdSpike”.", or the same for restart, with a Try Again button. Try Again sends the Quit Apple Event again, and the app cancelled it again. loginwindow's 45 s "failed to quit" timer fired, but changed nothing while the alert was open.
- **Apps after the app in loginwindow's list stay open.** loginwindow asks them to quit only once the app has quit.
- **One SIGTERM is not explained.** 50 min after restart 1, the job got a SIGTERM that launchd didn't send, with no Apple Event before it, and exited 0. It didn't happen again.

**Verdict: row B of the table in issue #90.** The request stops, launchd sends no SIGTERM, and `trustd` answers. That holds for logout, for restart from one run, and for shutdown by assumption. The app keeps `rustls-platform-verifier`, and stops the request while anything is Pending. Issue #66 (built-in roots) is closed as `wontfix`. Its branch, `fix/client/tls-built-in-roots`, is kept in case a shutdown run contradicts the assumption.

## Decision after the spikes

Keep the `SMAppService.agent` job, with these changes:

- The job plist sets `RunAtLoad`, `KeepAlive = {SuccessfulExit: false}`, `LimitLoadToSessionType = Aqua`, `ProcessType = Interactive` and `ExitTimeOut = 50`.
- While anything is Pending, the app is a regular app: it switches to `.regular` (Dock icon) as soon as something is Pending, and back to `.accessory` once nothing is. As a menu bar-only app, it couldn't stop the request.
- The Quit Apple Event of a logout, restart or shutdown carries one of six reasons: `logo`, `rlgo`, `rrst`, `rest`, `rsdn` or `shut`. With nothing Pending, the app exits at once. While anything is Pending, it replies `terminateCancel`, unmounts every Drive and opens the wait window.
- The wait has no time limit and no Cancel button, because loginwindow keeps the stopped request in flight until the app quits. Its only button is "Log Out Anyway…", "Restart Anyway…" or "Shut Down Anyway…", behind a warning such as "Log out without uploading?" with Log Out Anyway and Keep Waiting.
- A request that arrives during the wait, such as the one Try Again sends, joins it, and the wait window words itself after the latest request.
- Once nothing is Pending, the app quits, and loginwindow carries on with the request it stopped. The app doesn't send the request again.
- Paths that send only SIGTERM, with no Apple Event, can't be stopped: `launchctl bootout`, `sudo shutdown` and MDM. On a SIGTERM the app unmounts every Drive and has 45 s from the SIGTERM to Commit. launchd kills it 50 s after the SIGTERM, which leaves time to write the lost-Pending record.
- Everything a Commit needs, the session included, is in memory before the quit arrives. The app reads nothing from the Keychain once it starts quitting, since on the SIGTERM paths the data protection keychain may stop answering just as `trustd` does (not tested).
- The Client keeps checking TLS certificates through `rustls-platform-verifier`, so certificates the user added to macOS, such as a company's TLS-inspection root, keep working.
- The app exits as soon as nothing is Pending, so a logout with nothing Pending doesn't hold up the next login.

### Considered options after the spikes

- **Check certificates against roots built into the binary (`webpki-root-certs`), and keep a 45 s attempt with no wait (issue #66)**: rejected after the second spike. It loses the certificates the user added to macOS. It also loses Pending data the user didn't agree to lose whenever a Commit needs more than 45 s.
- **Keep the platform verifier and fall back to built-in roots when `trustd` is unreachable**: rejected. Two trust paths, and the fallback only ever runs at logout, so it would go untested.
- **Send the request again once nothing is Pending, or show a "Log Out Now" button**: not needed. loginwindow rejects a new request while the stopped one is in flight, and carries on by itself once the app quits.
- **Default `ExitTimeOut` (5 s)**: rejected. On the SIGTERM paths, most Commits would be cut short. A longer budget delays the next login by up to the same time, and only when something is Pending.

### Still open

- **Updates may break the job.** `SMAppService` records the bundle's code-signing hash when the job is registered. After an ad hoc rebuild, launchd refused to start the job ("Launch Constraint Violation") until the new bundle was registered with LaunchServices and opened once. Sparkle replaces the binary in the same way. The first Developer ID build must show whether a signed update keeps the job working. If it doesn't, the copy Sparkle relaunches after an update must register the job again while it runs, which fixed the ad hoc case.
- **Shutdown was not run, and restart ran once.** Both are assumed to behave like logout. If a shutdown run contradicts that, the fallback is the built-in roots on `fix/client/tls-built-in-roots`.
