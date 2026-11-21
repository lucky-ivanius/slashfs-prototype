# The macOS app

A SwiftUI menu bar app that runs the slashfs Client in its own process (ADR-0013). It links
`slashfs-ffi`, the UniFFI wrapper of `slashfs-client`, as a static library. Debug builds work
on Galileo as `com.slashfs.app.dev`, Release builds on mainnet as `com.slashfs.app`.

The app keeps its sign-in session in the data protection keychain, under its own access
group and services named after its bundle ID. The CLI keeps its session in the legacy
keychain, so the two never share a sign-in or prompt for each other's items.

A Debug build signed without a team has no access group, which the data protection keychain
needs. It keeps its session in the login keychain instead, still under its own services, so
local development needs no Apple Developer Program membership. Release builds always need
the data protection keychain.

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

```sh
scripts/build-rust.sh
xcodegen generate
xcodebuild -scheme slashfs -configuration Debug -destination 'platform=macOS,arch=arm64' -derivedDataPath build build
open build/Build/Products/Debug/slashfs.app
```

Or open `slashfs.xcodeproj` and run the `slashfs` scheme. Either way the Debug build is
signed ad hoc and keeps its session in the login keychain. After a rebuild, macOS may ask
for your login password the first time the new build reads the session, because the item
trusts the build that made it; choose Always Allow.

To use the data protection keychain as Release does, sign with your Apple Developer team:
copy `Config/Local.xcconfig.example` to `Config/Local.xcconfig`, set your team ID, and run
`xcodegen generate` again. Xcode makes the provisioning profile the keychain access group
needs.

At a launch that needs it, the app opens its setup window: sign in, then "Create a Drive" (a
first Mac) or "Enter Recovery Phrase" (another Mac). Create names the first Drive, shows its
24-word Recovery Phrase, and asks for 3 of its words, picked at random, before going on.
Recover takes the phrase, and a wrong one keeps nothing; the right one lists the account's
Drives to pick. Both paths then explain the macOS network-volume prompt, mount the Drives and
open them in Finder. The app keeps the step in its user defaults, with Drive IDs but never a
name or a word of the phrase, so a relaunch resumes there; the phrase itself is read back
from the Keychain only while setup shows it. While it shows the phrase, the window is left
out of screenshots and screen sharing. Until setup is over, the menu has "Continue Setup…".

The setup, "New Drive…", wait and Settings windows take slashfs.com's look (DESIGN.md in the
slashfs-website repo): a dark ground, hairlines, and one lime button per screen. The menu
stays a native menu.

The menu shows "Sign In…". It opens Clerk's sign-in page in your default browser and shows
"Finish signing in in your browser…" with Cancel until you finish, then your account's name
with Sign Out.

Clerk keeps an account that isn't on the invite list on its own sign-in page and never sends
the browser back, so for the app that sign-in ends after 5 minutes, or at Cancel. The menu
says only invited accounts can sign in while it waits, and that the invite list may be why
when it times out.

Signed in, the menu's top line says "Uploading 12.4 MB…" while anything is not yet uploaded,
and "All changes uploaded · 10:41" otherwise; the menu bar icon has a dot while it uploads.
Under it is every Drive on the account, with its state, and a submenu with "Open in Finder"
and the "Mounted" toggle. Drives mount at `~/slashfs/<Drive name>`. The app keeps the IDs of
the Drives toggled on in its user defaults, never their names, and mounts them at every
launch. Ejecting a Drive in Finder toggles it off. "New Drive…", under the Drives, asks
for a name and makes a Drive that starts toggled on and opens in Finder once it is mounted.

Quit, Sign Out and Settings' "Remove This Mac…" share one wait: they unmount every Drive and
wait until each has uploaded what it had left. If anything is left, a window lists each Drive
with what it has left to upload and closes by itself once nothing is; meanwhile the menu says
"Quitting once everything is uploaded…" (or signing out, or removing this Mac) and reopens
the window. "Quit Anyway…" ("Sign Out Anyway…", "Remove Anyway…") warns what is lost, then
gives up on it, and goes on within 2 seconds even if the Writer Leases can't be let go of,
as offline, since they expire by themselves. Sign Out then deletes the session and the Writer Lease holder IDs and keeps
the Master Key, so signing back in on this Mac needs no Recovery Phrase. "Remove This Mac…"
first warns that the Recovery Phrase is needed to come back, then deletes the Master Key too,
and forgets the toggles and any setup progress. Quitting while Sign Out waits quits once
signed out.

Settings has "Remove This Mac…" and About, with the version, each a hairline row.
