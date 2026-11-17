# The macOS App

A SwiftUI menu bar App that wraps the CLI bundled inside it (ADR-0013). It runs
`slashfs.app/Contents/MacOS/slashfs` with `--json --network <network>` and renders the events
the CLI writes. Debug builds use Galileo and release builds mainnet.

| Path | What it is |
| :-- | :-- |
| `project.yml` | The XcodeGen spec. The generated `slashfs.xcodeproj` is not committed. |
| `slashfs/` | The App target: the SwiftUI views (the menu, and the onboarding window in `Onboarding/`), the build's network, the CLI's path, and the AppKit calls behind `Desktop`. |
| `SlashfsKit/` | A local Swift package with the App's logic: `CLI`, the only code that starts a process, and `AppModel`, the state the views render. `AppModel` asks macOS to open a URL or bring the App to the front through `Desktop`, which the tests replace. Its tests use Swift Testing. |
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
