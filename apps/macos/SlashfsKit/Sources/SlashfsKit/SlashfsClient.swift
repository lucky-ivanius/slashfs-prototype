import Foundation
@_exported import SlashfsFFI

/// What the menu needs from the slashfs Client. The generated `Client` conforms to it, and the
/// calls throw `ClientError`
public protocol SlashfsClient: AnyObject, Sendable {
    func account() async throws -> Account?
    /// Listens for the browser and returns Clerk's sign-in page to open. Cancels any sign-in
    /// already running
    func beginSignIn() async throws -> String
    /// Waits for the user to finish in the browser. Throws `ClientError.SignInCancelled` once
    /// `cancelSignIn()` stops it
    func finishSignIn() async throws -> Account
    func cancelSignIn()
    /// Deletes the session from the Keychain. The Master Key stays, so signing back in needs no
    /// Recovery Key
    func signOut() async throws

    func drives() async throws -> DriveList
    /// Makes a Drive in `workspaceId`, or the personal Workspace with none. The account's first
    /// Drive also makes the Master Key. The Drive is not mounted
    func createDrive(name: String, workspaceId: String?) async throws -> DriveInfo
    /// Keeps the Master Key that `recoveryKey` spells, as 24 words or the code, if it opens the
    /// account. A wrong Recovery Key keeps nothing
    func recover(recoveryKey: String) async throws -> DriveList
    func recoveryKey() async throws -> RecoveryKey?
    func markRecoveryKeyCopied() async throws
    func remindsOfRecoveryKey() async throws -> Bool
    /// Starts mounting under `~/slashfs` and returns. The `watchMounts(listener:)` listener
    /// hears how it goes
    func mount(driveId: String) async throws
    /// Unmounts the Drive, which then uploads what is left. Throws if files are open on it
    func unmount(driveId: String) async throws
    /// Returns once every Drive has uploaded what it had left, or `discardPending()` gives up
    func unmountAll() async
    /// Gives up on everything still to upload, so a waiting `unmountAll()` returns. What it
    /// gives up on is lost
    func discardPending()
    /// Gives up on what is still to upload after `within` seconds, and keeps a record of it
    /// for `takeLostPending(driveId:)` at the next start
    func giveUpPendingAfter(within: TimeInterval)
    /// Force-unmounts every Drive a crash left on a dead server. Reads neither the network nor
    /// the Keychain
    func clearDeadMounts() async throws
    /// Bytes the Drive lost when the app last stopped before uploading, 0 when only names or
    /// folders changed, or `nil` if it lost none. Each loss is told once
    func takeLostPending(driveId: String) async throws -> UInt64?
    func watchMounts(listener: any MountListener) throws

    func agents() async throws -> [AgentInfo]
    /// The token exists only in the answer. The app shows it once and keeps it nowhere
    func createAgent(name: String, drives: [AgentDriveChoice]) async throws -> CreatedAgent
    /// The Agent's token stops working at once
    func removeAgent(workspaceId: String, agentId: String) async throws

    func createWorkspace(name: String) async throws -> WorkspaceInfo
    /// Succeeds the same whether or not a slashfs account has the email, and adds nobody until
    /// they accept
    func inviteMember(workspaceId: String, email: String) async throws
    func declineInvitation(workspaceId: String) async throws
}

extension Client: SlashfsClient {}
