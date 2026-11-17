# Apps wrap the CLI and drive it through its JSON output

Most users will set up and use slashfs through an App, starting with a SwiftUI menu bar App for macOS in `apps/macos/`. The CLI stays for development and advanced users. Each App is a thin shell around the CLI. It runs the `slashfs` binary bundled inside it with `--json` and reads the newline-delimited JSON events the binary writes. The App links no Rust and holds no keys. It does no cryptography and makes no Relayer, 0G or Keychain calls. Lease logic stays in the CLI too. A Linux or Windows App later is another shell over the same CLI, and the JSON output is the one contract that Apps and scripts share.

Three rules follow:

- **Mounts never run in the App process.** A Drive is mounted `hard` over loopback NFS (ADR-0001), so if the process serving it dies, every file call on the Drive hangs. Every mount the App starts is a launchd job running `slashfs`, as `slashfs agent install` does today. launchd restarts the job after a crash, and the job keeps its Writer Lease holder ID (ADR-0012). "Mount at login" is a per-Drive switch on that job. Quitting or crashing the App leaves Drives mounted.
- **There is one `slashfs` binary, and it lives in the App bundle** at `slashfs.app/Contents/MacOS/slashfs`. The CLI on `PATH` is a symlink to it, made by the App or by the Homebrew cask. Keychain items made through the legacy Keychain API trust the binary that created them, launchd jobs name the binary's path, and macOS can key an app's network-volume grant to its executable path (ADR-0001). Two copies of the binary would therefore prompt for each other's Keychain items and run each other's jobs.
- **The JSON output is versioned.** Every event carries `"v": 1`. A command ends with a `result` event, or an `error` event with a stable error code, and long-running commands emit `progress` events and command-specific events (`open_url`, `recovery_phrase`) along the way. Secrets travel only over pipes: the App writes a Recovery Phrase to `recover`'s stdin, and shows the one `init` sends without storing it. The App refuses to run a CLI whose major version it does not know.

## Considered Options

- **A Rust library linked into each App through FFI** (UniFFI or similar): rejected for now. Sign-in, the Keychain, the Drive directory, mounting, status and the launchd agent all live in `crates/cli`, so FFI first needs a library crate extracted from it, and then a binding layer per platform. The App would also need its own Keychain access, which leads back to the two-binary problem above. The FSKit mount (ADR-0001) will need Swift bridged to Rust, but in a file system extension, not in the App.
- **The App serves mounts itself**: rejected. Quitting or crashing the App would hang every Drive it serves.
- **The App spawns a detached `slashfs mount`**: rejected. Nothing restarts it after a crash.
- **A separate CLI binary from a Homebrew tap**, as SPEC §10 assumed: rejected, for the Keychain and launchd reasons above.

## Consequences

- The CLI gains a global `--json` flag, `status --json --watch`, and a way to mount through a launchd job without mounting at login. Human-readable output stays the default.
- "Mount at login" depends only on where a Drive's job file is. launchd loads `~/Library/LaunchAgents/` at every login, so a Drive with the switch on has its job there, and a Drive with the switch off has it in `~/Library/Application Support/slashfs/jobs/`, loaded with `launchctl bootstrap` only when the user mounts it. Turning the switch on or off moves the file, and does not mount or unmount the Drive. Ejecting or unmounting a Drive never changes the switch.
- Sign-in stays in the CLI, using Clerk's OAuth flow with PKCE and a loopback redirect on `127.0.0.1`, because the Relayer accepts only OAuth access tokens. The CLI sends the sign-in URL as an `open_url` event, and the App opens it in the default browser. Clerk's Swift SDK was rejected: it produces a Clerk session rather than an OAuth token, and it would put sign-in in the App.
- A job names the binary's real path. The CLI resolves the `PATH` symlink before it writes a job, so the job points into the App bundle.
- The App cannot be sandboxed: the sandbox blocks `launchctl`, `mount_nfs`, writing to `~/Library/LaunchAgents` and loopback NFS. The App uses the hardened runtime, is notarized with a Developer ID, and ships as a DMG and a Homebrew cask, outside the Mac App Store. Updates come through `brew upgrade` for the alpha.
- When the CLI runs from inside the App bundle, it posts notifications through `UNUserNotificationCenter` under the App's name. A development build of the CLI keeps `osascript`.
- Each App build is fixed to one network: release builds use mainnet and debug builds use Galileo. The App has no network picker and always passes `--network` to the CLI.
- `seed` and `cat` stay CLI-only.
