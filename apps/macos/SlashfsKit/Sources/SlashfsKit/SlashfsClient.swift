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
    /// Deletes the session from the Keychain. The Master Key stays, so signing back in on
    /// this Mac needs no Recovery Key.
    func signOut() async throws

    /// Every Drive on the account, as this Mac sees them.
    func drives() async throws -> DriveList
    /// Makes a Drive called `name` in the Workspace `workspaceId`, or with none in the
    /// personal Workspace. The account's first Drive also makes the Master Key, which shows
    /// nowhere. It is not mounted.
    func createDrive(name: String, workspaceId: String?) async throws -> DriveInfo
    /// Keeps the Master Key `recoveryKey` spells, as the 24 words or the code, on this Mac,
    /// once it opens the account, and returns the Drives as this Mac now sees them. A wrong
    /// Recovery Key keeps nothing.
    func recover(recoveryKey: String) async throws -> DriveList
    /// The Recovery Key of the Master Key this Mac keeps, if it keeps one. The app reads it
    /// only for "Show Recovery Key", after the Mac's login password or Touch ID.
    func recoveryKey() async throws -> RecoveryKey?
    /// Records that the user copied their Recovery Key, so no Mac reminds them again.
    func markRecoveryKeyCopied() async throws
    /// Whether to remind the user to copy their Recovery Key: this Mac keeps the Master
    /// Key, only one Mac has opened the account's Drives, and the user hasn't copied it.
    func remindsOfRecoveryKey() async throws -> Bool
    /// Starts mounting Drive `driveId` in its folder under `~/slashfs`. The listener given to
    /// `watchMounts(listener:)` hears how it goes.
    func mount(driveId: String) async throws
    /// Unmounts Drive `driveId`, which then uploads what is left. Throws if files are open
    /// on it.
    func unmount(driveId: String) async throws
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
    /// Force-unmounts every Drive a crash left on a dead server, whose calls hang. It reads
    /// neither the network nor the Keychain.
    func clearDeadMounts() async throws
    /// The bytes of changes Drive `driveId` lost when the app last stopped before uploading
    /// them (0 when only names or folders changed), or `nil` if it lost none. Each loss is
    /// told once.
    func takeLostPending(driveId: String) async throws -> UInt64?
    /// Tells `listener` about every mount now, then whenever one changes.
    func watchMounts(listener: any MountListener) throws

    /// The Admin's Agents, each with its Drives, their access and when it last connected.
    func agents() async throws -> [AgentInfo]
    /// Makes an Agent called `name` for `drives`, and returns it with its token, which
    /// exists only in the answer: the app shows it once and keeps it nowhere.
    func createAgent(name: String, drives: [AgentDriveChoice]) async throws -> CreatedAgent
    /// Removes an Agent. Its token stops working at once.
    func removeAgent(workspaceId: String, agentId: String) async throws

    /// Makes a shared Workspace called `name`, whose first Admin is the account.
    func createWorkspace(name: String) async throws -> WorkspaceInfo
    /// Invites `email` to the shared Workspace `workspaceId`, which the account is an Admin
    /// of. It succeeds the same whether or not a slashfs account has the email, and adds
    /// nobody until they accept.
    func inviteMember(workspaceId: String, email: String) async throws
    /// Accepts the account's invitation to the shared Workspace `workspaceId`. Its Drives
    /// list once an Admin's app seals the Workspace Key to the account.
    func acceptInvitation(workspaceId: String) async throws
    /// Declines the account's invitation to the shared Workspace `workspaceId`, which is then
    /// gone.
    func declineInvitation(workspaceId: String) async throws
}

extension Client: SlashfsClient {}
