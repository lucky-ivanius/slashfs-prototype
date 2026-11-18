# The macOS App

A SwiftUI menu bar App that wraps the CLI bundled inside it (ADR-0013). It runs
`slashfs.app/Contents/MacOS/slashfs` with `--json --network <network>` and renders the events
the CLI writes. Debug builds use Galileo and release builds mainnet.

| Path | What it is |
| :-- | :-- |
| `project.yml` | The XcodeGen spec. The generated `slashfs.xcodeproj` is not committed. |
| `slashfs/` | The App target: the SwiftUI views (the menu; the onboarding window in `Onboarding/`, which signs in, then sets up or recovers; the Drive name form and the Recovery Phrase sheet in `Setup/`; the "New Drive…" window in `NewDrive/`), the build's network, the CLI's path, and the AppKit and UserNotifications calls behind `Desktop`. |
| `SlashfsKit/` | A local Swift package with the App's logic: `CLI`, the only code that starts a process, and `AppModel`, the state the views render. `AppModel` lists the Drives each time the menu opens, watches the status with `status --watch` while the menu or a window is open, and reads it every 10 s otherwise. It makes Drives with `init`, holding the Recovery Phrase the CLI sends only until its sheet closes, and recovers with `recover`, writing the phrase to the CLI's stdin. It asks macOS to open a URL, bring the App to the front, or allow notifications through `Desktop`, which the tests replace. Its tests use Swift Testing. |
| `scripts/build-cli.sh` | The build phase that runs `cargo build --release --locked` and puts the CLI in the bundle. |

Build and test from this folder. You need Xcode, XcodeGen (`brew install xcodegen`) and a Rust
toolchain:

```sh
xcodegen generate
xcodebuild -scheme slashfs -destination 'platform=macOS,arch=arm64' test
```

The tests drive `AppModel` through `CLI` against a fake `slashfs` script that replays the
recorded event streams in `fixtures/cli-json/` at the repo root. The CLI's Rust tests read the
same recordings.
