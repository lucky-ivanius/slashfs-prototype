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
    /// Deletes the session from the Keychain. The Master Key stays.
    func signOut() async throws

    /// Every Drive on the account, as this Mac sees them.
    func drives() async throws -> DriveList
    /// Starts mounting Drive `driveId` at `~/slashfs/<name>`. The listener given to
    /// `watchMounts(listener:)` hears how it goes.
    func mount(driveId: String) async throws
    /// Unmounts Drive `driveId`, which then uploads what is left. Throws if files are open
    /// on it.
    func unmount(driveId: String) async throws
    /// Unmounts every Drive, and returns once each has uploaded what it had left.
    func unmountAll() async
    /// Tells `listener` about every mount now, then whenever one changes.
    func watchMounts(listener: any MountListener) throws
}

extension Client: SlashfsClient {}
