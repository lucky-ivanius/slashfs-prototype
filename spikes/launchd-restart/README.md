# Spike: launchd keeps the menu bar app running (issue #54)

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
| `Sources/main.swift` | The app. Logs every start, signal, quit Apple Event (with its reason and sender) and workspace notification to `~/Library/Logs/slashfs-launchd-spike.log`. A copy not started by launchd, with the job enabled, runs `launchctl kickstart` and exits 0. |
| `Resources/` | `Info.plist` and the launchd plist. |
| `build.sh` | Builds, signs ad hoc and installs at `$SPIKE_APP` (default `~/Applications/LaunchdSpike.app`). |
| `measure.sh` | Registers the job, sends signals and times the restart, sends Quit, opens the app from Finder, and reads the menu bar icon through Accessibility. |

Run it: `./build.sh && ./measure.sh register`, then `./measure.sh signal KILL 15`,
`./measure.sh quit`, `./measure.sh finder` and so on. `SIGUSR1` makes the app `exit(1)`;
`SIGUSR2` makes it `abort()`.
