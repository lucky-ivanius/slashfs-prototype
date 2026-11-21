import Foundation
@_exported import SlashfsFFI

/// What the menu needs from the slashfs Client. The generated `Client` from slashfs-ffi
/// conforms to it as it is; tests use a fake.
///
/// The calls throw `ClientError`.
public protocol SlashfsClient: AnyObject, Sendable {
    /// Who is signed in on this Mac, if anyone. It reads only the Keychain.
    func account() async throws -> Account?
    /// Begins signing in: listens for the browser, and returns Clerk's sign-in page for the
    /// app to open. A sign-in already running is cancelled.
    func beginSignIn() async throws -> String
    /// Waits for the user to finish the begun sign-in in the browser, and returns who
    /// signed in. Throws `ClientError.SignInCancelled` once `cancelSignIn()` stops it.
    func finishSignIn() async throws -> Account
    /// Stops the sign-in that has begun, so nothing is left listening.
    func cancelSignIn()
    /// Deletes the session and the Writer Lease holder IDs from the Keychain. The Master Key
    /// stays, so signing back in on this Mac needs no Recovery Phrase.
    func signOut() async throws
    /// Signs out as `signOut()` does, and deletes the Master Key from the Keychain too, so
    /// opening the Drives on this Mac again needs the Recovery Phrase. It needs no sign-in.
    func removeDevice() async throws

    /// Every Drive on the account, as this Mac sees them.
    func drives() async throws -> DriveList
    /// Makes a Drive called `name`. The account's first Drive also makes the Master Key, and
    /// comes with its Recovery Phrase. It is not mounted.
    func createDrive(name: String) async throws -> CreatedDrive
    /// Keeps the Master Key `phrase` spells on this Mac, once it opens at least one of the
    /// account's Drives, and returns the Drives as this Mac now sees them. A wrong phrase
    /// keeps nothing.
    func recover(phrase: String) async throws -> DriveList
    /// The Recovery Phrase of the Master Key this Mac keeps, if it keeps one. The app reads
    /// it only while setting up.
    func recoveryPhrase() async throws -> String?
    /// Starts mounting Drive `driveId` at `~/slashfs/<name>`. The listener given to
    /// `watchMounts(listener:)` hears how it goes.
    func mount(driveId: String) async throws
    /// Unmounts Drive `driveId`, which then uploads what is left. Throws if files are open
    /// on it.
    func unmount(driveId: String) async throws
    /// Makes Drive `driveId`, mounted read-only, writable here: once the other Mac has
    /// uploaded what it had left and let go, the Drive mounts again, writable. It returns
    /// once that has started; the listener hears the mount as `.takingOver` meanwhile.
    func takeOver(driveId: String) async throws
    /// Stops making Drive `driveId` writable while it still waits for the other Mac. The
    /// Drive stays read-only.
    func cancelTakeOver(driveId: String) throws
    /// Unmounts every Drive, and returns once each has uploaded what it had left, or once
    /// `discardPending()` gives up on it.
    func unmountAll() async
    /// Gives up on what every Drive being unmounted still has to upload, so a waiting
    /// `unmountAll()` returns within moments. What it gives up on is lost.
    func discardPending()
    /// Gives up on what every Drive still has to upload once `within` seconds have passed,
    /// as at logout. A waiting `unmountAll()` returns soon after, and what was given up on
    /// stays on record for `takeLostPending(driveId:)` at the next start.
    func giveUpPendingAfter(within: TimeInterval)
    /// Force-unmounts every Drive a crash left on a dead server, whose calls hang, and
    /// returns how many. It reads neither the network nor the Keychain.
    func clearDeadMounts() async throws -> UInt32
    /// The bytes of changes Drive `driveId` lost when the app last stopped before uploading
    /// them (0 when only names or folders changed), or `nil` if it lost none. Each loss is
    /// told once.
    func takeLostPending(driveId: String) async throws -> UInt64?
    /// Tells `listener` about every mount now, then whenever one changes.
    func watchMounts(listener: any MountListener) throws
}

extension Client: SlashfsClient {}
