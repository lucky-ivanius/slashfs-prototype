# The macOS app

A SwiftUI menu bar app that runs the slashfs Client in its own process (ADR-0013). It links
`slashfs-ffi`, the UniFFI wrapper of `slashfs-client`, as a static library. Debug builds work
on testnet as `com.slashfs.app.dev`, Release builds on mainnet as `com.slashfs.app`.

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
| `Config/` | Per-configuration settings. `Local.xcconfig`, which git ignores, sets your signing team. `LaunchAgent.plist` is the login job's plist, which the build fills in with the bundle ID. |
| `slashfs/` | The app target: the SwiftUI menu, the menu bar icon, the build's network and keychain access group, and its entitlements; the app delegate, which gets the app through Quit and logout and posts notifications; and the login job, through `SMAppService`. |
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

The app registers itself as a login job at its first launch, since "Launch at login" is on
by default, and the copy you opened hands off to the job and exits. That copy is the one
Xcode's debugger follows, so to debug, turn "Launch at login" off in Settings first, or run
`defaults write com.slashfs.app.dev launchAtLogin -bool false`. `launchctl print
gui/$(id -u)/com.slashfs.app.dev.agent` shows the job. After a rebuild, launchd may refuse
the job until it is registered again; the copy you open does that by itself, and runs the
app on its own if it still can't hand off. If the job still won't start (`job state = spawn
failed`, and Console shows "Launch Constraint Violation"), LaunchServices probably knows
two copies of the Debug app, such as `build/Build/Products/Debug/slashfs.app` next to the
one you open. Its job then gets no code hash to match. Quit slashfs, run `lsregister -u` on
the copy you don't use (`lsregister` is in
`/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/`),
run `launchctl bootout gui/$(id -u)/com.slashfs.app.dev.agent`, and open the app again.

To use the data protection keychain as Release does, sign with your Apple Developer team:
copy `Config/Local.xcconfig.example` to `Config/Local.xcconfig`, set your team ID, and run
`xcodegen generate` again. Xcode makes the provisioning profile the keychain access group
needs.

At a launch that needs it, the app opens its setup window, which shows no phrase and no key
(ADR-0019). After signing in, the Drives on the account decide the next step:

- A new account names its first Drive. That makes the Master Key, kept in the Keychain.
- A Mac whose Keychain already has the Master Key, through iCloud Keychain, picks which of
  the account's Drives to mount.
- A Mac without it, for an account that is set up, asks for the Recovery Key, as the 24 words
  or the code. A wrong one keeps nothing; the right one lists the Drives to pick. "Check
  Again" lists the Drives again, in case iCloud Keychain has brought the key meanwhile.

Every path then explains the macOS network-volume prompt, mounts the Drives and opens them in
Finder. The app keeps the step in its user defaults, with Drive IDs but never a name or a
key, so a relaunch resumes there. While it asks for the Recovery Key, the window is left out
of screenshots and screen sharing. Until setup is over, the menu has "Continue Setup…".

With a keychain access group, the Master Key is a synchronizable item, so iCloud Keychain
carries it to the user's other Macs; the session and the device ID stay on this Mac. A Debug
build signed ad hoc keeps everything in the login keychain, which doesn't sync, so a second
Mac on such a build enters the Recovery Key.

The setup, "New Drive…", wait, Recovery Key and Settings windows take slashfs.com's look (DESIGN.md in the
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
and the "Mounted" toggle. Drives mount at `~/slashfs/<account>/workspaces/<Workspace ID>/<Drive ID>` (ADR-0021). The app keeps the IDs of
the Drives toggled on in its user defaults, never their names, and mounts them at every
launch. Ejecting a Drive in Finder toggles it off. "New Drive…", under the Drives, asks
for a name and makes a Drive that starts toggled on and opens in Finder once it is mounted.

Quit and Sign Out share one wait: they unmount every Drive and
wait until each has uploaded what it had left. If anything is left, a window lists each Drive
with what it has left to upload and closes by itself once nothing is; meanwhile the menu says
"Quitting once everything is uploaded…" (or signing out) and reopens
the window. "Quit Anyway…" ("Sign Out Anyway…") warns what is lost, then
gives up on it, and goes on within 2 seconds even if the Client hasn't finished unmounting
the Drives, as offline. Sign Out then deletes the session and keeps the Master Key, so
signing back in on this Mac needs no Recovery Key. Nothing deletes the Master Key: it syncs,
and deleting it here would delete it on every Mac. Quitting while Sign Out waits quits once
signed out.

Settings has who this Mac is signed in as, "Show Recovery Key…", "Launch at login" and
About, with the version, each a hairline row. "Show Recovery Key…" asks for the Mac's login
password or Touch ID, then opens a window with the 24 words and the code, each with Copy.
Copy marks the pasteboard item concealed, so clipboard managers that honour the marker keep
no history of it, and the window is left out of screenshots and screen sharing. The first
mount on each Mac records a random device ID with the Coordinator. While only one Mac has
opened the account's Drives and the user hasn't copied the key, the menu has "Copy Your
Recovery Key…"; a Copy, or a second Mac opening a Drive, ends it on every Mac.

## Launch at login and restarts

"Launch at login", on by default, registers the app's own executable as an
`SMAppService.agent` job (SPEC §5.7, ADR-0013): `Contents/Library/LaunchAgents/<bundle
ID>.agent.plist`. launchd starts the app at every login, and again at once after a crash
(10 s after it started, if it crashed sooner), but not after it exits 0. Quit, Sign Out and
every other deliberate stop exit 0. A copy opened from Finder while the job runs reaches the
running copy; while it doesn't, the new copy starts the job with `launchctl kickstart` and
exits 0 before it reads the Keychain or mounts anything. A second copy started some other
way stops too.

Turning "Launch at login" off unregisters the job, but only as the app quits when the job
runs this copy, since unregistering stops it; until then the app still restarts after a
crash. If System Settings › Login Items has the app turned off, Settings says so and opens
it there.

At every start the app first force-unmounts Drives a crash left on a dead server, whose
calls would hang, then mounts the toggled Drives again. Several Macs can write to one Drive
at once (ADR-0014), so a Drive another Mac also has mounted mounts here as usual.

While anything is not yet uploaded, the app shows a Dock icon, since loginwindow asks a menu
bar-only app to quit too late to stop a logout. At logout, restart and shut down, loginwindow
asks the app to quit. With nothing left to upload, the app unmounts every Drive and exits at
once. Otherwise it stops the request, unmounts every Drive, even with files open, and opens
the wait window, "Uploading before logging out", with no time limit. Once every Drive has
uploaded its changes, the app quits and the Mac logs out by itself. "Log Out Anyway…" gives up
on what is left after a warning. macOS shows its own "“slashfs” interrupted logout." alert
next to the window; its Try Again joins the same wait.

A SIGTERM with no request before it, from `launchctl bootout`, `sudo shutdown` or MDM, can't
be stopped. The app unmounts every Drive and gives them 45 s from the SIGTERM to upload what
they have left, then exits; launchd kills it 50 s after the SIGTERM. While a Drive uploads as
it quits, `~/Library/Application Support/slashfs/` holds a record of how much it has left. If
the upload fails, runs out of time or the app is killed, the next start finds the record and
posts a notification such as "Changes to Work weren’t uploaded: 12.4 MB of changes were lost
when slashfs stopped before uploading them." The app writes no log file.
