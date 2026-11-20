# The macOS app

A SwiftUI menu bar app that runs the slashfs Client in its own process (ADR-0013). It links
`slashfs-ffi`, the UniFFI wrapper of `slashfs-client`, as a static library. Debug builds work
on Galileo as `com.slashfs.app.dev`, Release builds on mainnet as `com.slashfs.app`.

The app keeps its sign-in session in the data protection keychain, under its own access
group and services named after its bundle ID. The CLI keeps its session in the legacy
keychain, so the two never share a sign-in or prompt for each other's items.

| Path | What it is |
| :-- | :-- |
| `project.yml` | The XcodeGen spec. The generated `slashfs.xcodeproj` is not committed. |
| `Config/` | Per-configuration settings. `Local.xcconfig`, which git ignores, sets your signing team. |
| `slashfs/` | The app target: the SwiftUI menu, the menu bar icon, the build's network and keychain access group, and its entitlements. |
| `SlashfsKit/` | A local Swift package. `SlashfsFFI` is the generated bindings and the XCFramework. `SlashfsKit` has the `SlashfsClient` protocol the generated `Client` conforms to, and `MenuModel`, the menu's state and words. Its tests use Swift Testing and a `FakeClient`. |
| `scripts/build-rust.sh` | Builds `slashfs-ffi` for Apple Silicon as `SlashfsKit/Frameworks/SlashfsFFI.xcframework` and writes the bindings to `SlashfsKit/Sources/SlashfsFFI/`. Neither is committed. |

## Build and test

You need Xcode, XcodeGen (`brew install xcodegen`) and a Rust toolchain. From this folder:

```sh
scripts/build-rust.sh
xcodegen generate
xcodebuild -scheme slashfs -destination 'platform=macOS,arch=arm64' -derivedDataPath build CODE_SIGNING_ALLOWED=NO test
```

Run `scripts/build-rust.sh` again after every Rust change, so the app runs the current code.
`swift test` in `SlashfsKit/` runs the same tests without Xcode's project.

## Run it

The data protection keychain refuses an app that isn't signed with a team, so an unsigned
build starts but only says it couldn't start. To sign in:

1. Copy `Config/Local.xcconfig.example` to `Config/Local.xcconfig` and set your team ID.
2. Run `xcodegen generate`, open `slashfs.xcodeproj`, and run the `slashfs` scheme. Xcode
   makes the development provisioning profile the keychain access group needs.

The menu shows "Sign In…". It opens Clerk's sign-in page in your default browser and shows
"Finish signing in in your browser…" with Cancel until you finish, then your account's name
with Sign Out. Sign Out deletes the session from the Keychain.

Clerk keeps an account that isn't on the invite list on its own sign-in page and never sends
the browser back, so for the app that sign-in ends after 5 minutes, or at Cancel. The menu
says only invited accounts can sign in while it waits, and that the invite list may be why
when it times out.
