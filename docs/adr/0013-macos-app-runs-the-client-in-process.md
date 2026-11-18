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
- Quit, Sign Out and Sparkle updates all unmount first and wait until nothing is Pending, with a "Quit Anyway" that discards it after a warning.
- The app keeps its secrets in the data protection keychain under its own access group, which needs a Developer ID provisioning profile. The CLI keeps the legacy keychain and its own sign-in, so on a developer's Mac the two never prompt each other.
- `slashfs agent` leaves the CLI. The app owns mounting at login.
- The network is fixed per build, as for the Relayer: Debug talks to Galileo as `com.slashfs.app.dev`, Release to mainnet as `com.slashfs.app`.

## Spike findings (issue #54)

The spike ([`spikes/launchd-restart/`](https://github.com/0verlabs/slashfs/tree/prototype/launchd-restart/spikes/launchd-restart), kept on the `prototype/launchd-restart` branch) ran a SwiftUI menu bar app as an `SMAppService.agent` job on macOS 27.2.1 (26B131), Apple Silicon, signed ad hoc.

- **The job runs the menu bar app.** launchd starts the app's own executable, and its menu bar icon shows after every start, restart and login.
- **Restarts.** After `kill -9`, `abort()`, SIGSEGV or `exit(1)`, launchd starts the app again at once (within 0.03 s) if it ran at least 10 s, and otherwise 10 s after it started. After Quit (exit 0) it does not. Every deliberate stop must therefore exit 0, and an app that crashes during startup restarts every 10 s.
- **Finder.** With the job running, LaunchServices sends a Finder open to the running copy, so no second process starts. With the job stopped, the copy Finder starts runs `launchctl kickstart` and exits 70 ms later. That copy must make this check before it touches the Keychain, the mounts or the lease.
- **Logout.** In three logouts, loginwindow first sent the Quit Apple Event with the reason `rlgo` (kAEReallyLogOut). launchd sent SIGTERM about 2–3 s later and SIGKILL `ExitTimeOut` after that. The default `ExitTimeOut` is 5 s; with 60 in the plist, launchd waited exactly 60 s. No dialog appeared, and the login window came up at once.
- **During logout the app can't check certificates through macOS.** The main thread, DNS, TCP and the legacy Keychain kept working for the whole hold. Every certificate check through macOS failed, because the app can no longer reach the per-user `trustd`. That covers URLSession and the `rustls-platform-verifier` that the Client's `reqwest` uses. rustls with built-in roots kept working.
- **The next login waits for the job.** The new session of the same user only went on 0.1 s after launchd killed the old job, 56 s after the password was accepted.

**Decision after the spike: keep the `SMAppService.agent` job**, with these changes:

- The job plist sets `RunAtLoad`, `KeepAlive = {SuccessfulExit: false}`, `LimitLoadToSessionType = Aqua`, `ProcessType = Interactive` and `ExitTimeOut = 50`.
- The app starts unmounting and Committing when the Quit Apple Event arrives with a logout, restart or shutdown reason: it replies `terminateLater`, and treats a later SIGTERM as the same request. The 45 s budget counts from the Apple Event. launchd kills the app about 52 s after it, which leaves time to write the lost-Pending record.
- The Client checks TLS certificates against roots built into the binary (`webpki-root-certs`), not through `rustls-platform-verifier`. That way a Commit can still reach the Relayer and 0G at logout.
- Everything a Commit needs, the session included, is in memory before the quit arrives. The app reads nothing from the Keychain at logout, since the data protection keychain may stop answering just as `trustd` does (not tested).
- The app exits as soon as nothing is Pending, so a logout with nothing Pending doesn't hold up the next login.

### Considered options after the spike

- **Keep the platform verifier and fall back to built-in roots when `trustd` is unreachable**: rejected. Two trust paths, and the fallback only ever runs at logout, so it would go untested. Built-in roots lose certificates the user added to the system, such as a company's TLS-inspection root, which matters little for a closed alpha. Root updates ship with app updates.
- **Default `ExitTimeOut` (5 s)**: rejected. Most Commits would be cut short. A longer budget delays the next login by up to the same time, and only when something is Pending.

### Still open

- **Updates may break the job.** `SMAppService` records the bundle's code-signing hash when the job is registered. After an ad hoc rebuild, launchd refused to start the job ("Launch Constraint Violation") until the new bundle was registered with LaunchServices and opened once. Sparkle replaces the binary in the same way. The first Developer ID build must show whether a signed update keeps the job working. If it doesn't, the copy Sparkle relaunches after an update must register the job again while it runs, which fixed the ad hoc case.
- **Shutdown and restart** were not tested. The app treats their Apple Event reasons like logout.
