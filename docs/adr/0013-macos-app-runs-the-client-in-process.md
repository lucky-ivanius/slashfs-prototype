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

- A crash of the app leaves a `hard` mount on a dead server, so file calls on the Drive hang. The app registers its own executable as an `SMAppService.agent` job with `KeepAlive = {SuccessfulExit: false}`: launchd starts it at login and again after a crash, but not after Quit. The restart force-unmounts first and claims the lease with the holder ID ADR-0012 keeps, under the app's own Keychain group. An app opened from Finder hands off to the launchd job and exits, so only one copy runs. This needs a spike; if it fails, the fallback is a plain `SMAppService.mainApp` login item, and a crash hangs the Drive until the user reopens the app.
- Quit, Sign Out and Sparkle updates all unmount first and wait until nothing is Pending, with a "Quit Anyway" that discards it after a warning.
- The app keeps its secrets in the data protection keychain under its own access group, which needs a Developer ID provisioning profile. The CLI keeps the legacy keychain and its own sign-in, so on a developer's Mac the two never prompt each other.
- `slashfs agent` leaves the CLI. The app owns mounting at login.
- The network is fixed per build, as for the Relayer: Debug talks to Galileo as `com.slashfs.app.dev`, Release to mainnet as `com.slashfs.app`.
