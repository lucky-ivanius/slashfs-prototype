# The macOS App

A SwiftUI menu bar App that wraps the CLI bundled inside it (ADR-0013). It runs
`slashfs.app/Contents/MacOS/slashfs` with `--json --network <network>` and renders the events
the CLI writes. Debug builds use Galileo and release builds mainnet.

| Path | What it is |
| :-- | :-- |
| `project.yml` | The XcodeGen spec. The generated `slashfs.xcodeproj` is not committed. |
| `slashfs/` | The App target: the SwiftUI views, the build's network and the CLI's path. |
| `SlashfsKit/` | A local Swift package with the App's logic: `CLI`, the only code that starts a process, and `AppModel`, the state the views render. Its tests use Swift Testing. |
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
