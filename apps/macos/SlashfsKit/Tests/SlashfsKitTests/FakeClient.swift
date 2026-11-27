import Foundation
import Testing
import os
import SlashfsKit

extension DriveInfo {
    /// A Drive of the personal Workspace of the account the fake signs in as, unless it
    /// names another.
    init(id: String, name: String) {
        self.init(id: id, name: name, workspaceId: FakeClient.personal.id)
    }
}

extension DriveList {
    /// A list on an account whose only Workspace is its personal one, which may make no
    /// shared ones, as in the alpha.
    init(drives: [DriveInfo], unopened: UInt32) {
        self.init(
            drives: drives, unopened: unopened, workspaces: [FakeClient.personal],
            canCreateWorkspaces: false, invitations: [])
    }
}

/// A Client with no Keychain and no browser. A test sets what each call returns, and holds
/// a sign-in open until it says how the browser came back.
final class FakeClient: SlashfsClient, Sendable {
    private struct State {
        var account: Result<Account?, ClientError> = .success(nil)
        var signInPage: Result<String, ClientError> = .success(FakeClient.signInPage)
        var signOut: Result<Void, ClientError> = .success(())
        /// The `finishSignIn()` waiting for the browser.
        var waiting: CheckedContinuation<Account, any Error>?
        /// Whether `beginSignIn()` waits for `letSignInBegin()`.
        var holdsBeginning = false
        var beginning: CheckedContinuation<Void, Never>?
        /// Whether a begun sign-in is listening: from `beginSignIn()` until it finishes or
        /// is cancelled.
        var isListening = false
        var cancels = 0
        var signOuts = 0
        var drives: Result<DriveList, ClientError> = .success(DriveList(drives: [], unopened: 0))
        var mountFailures: [String: ClientError] = [:]
        var unmountFailures: [String: ClientError] = [:]
        var mounts: [String] = []
        var unmounts: [String] = []
        var unmountAlls = 0
        var discards = 0
        /// Whether `discardPending()` gave up on what the Drives being unmounted had left.
        var discarded = false
        /// Whether `unmountAll()` keeps waiting after `discardPending()`, as when the Client
        /// is slow to finish unmounting.
        var holdsAfterDiscarding = false
        var listener: (any MountListener)?
        /// Every mount the Client keeps, as the listener last heard.
        var reports: [String: MountReport] = [:]
        /// The order of the calls that matter to Sign Out and Quit.
        var calls: [String] = []
        /// Whether `unmountAll()` waits for `letUnmountingAllFinish()`.
        var holdsUnmountingAll = false
        var unmountingAll: CheckedContinuation<Void, Never>?
        /// The Recovery Key of the Master Key this Mac keeps, if it keeps one.
        var keptKey: RecoveryKey?
        /// The Recovery Key of the account's Master Key, once it has one.
        var accountKey: RecoveryKey?
        /// Whether the Client reminds the user to copy their Recovery Key.
        var reminds = false
        var remindFailure: ClientError?
        var recoveryKeyFailure: ClientError?
        var recoverFailure: ClientError?
        var copiedCalls = 0
        /// Every Drive on the account, whether or not this Mac opens it.
        var accountDrives: [DriveInfo] = []
        var createFailure: ClientError?
        var created: [String] = []
        var keyReads = 0
        var recoveries = 0
        /// What each Drive's last run quit without uploading, by Drive ID, until taken.
        var lostPending: [String: UInt64] = [:]
        /// The calls a start makes, in order: clearing dead mounts, reading the account,
        /// taking what was lost and mounting.
        var startCalls: [String] = []
        /// Each deadline `giveUpPendingAfter(within:)` set, in seconds.
        var deadlines: [TimeInterval] = []
        /// The Admin's Agents, as the Coordinator keeps them.
        var agents: [AgentInfo] = []
        var agentsFailure: ClientError?
        var createAgentFailure: ClientError?
        var removeAgentFailure: ClientError?
        /// Each Agent made, with the Drives it was made for.
        var madeAgents: [(name: String, drives: [AgentDriveChoice])] = []
        var removedAgents: [String] = []
        var agentLists = 0
        /// The shared Workspaces this Mac opens.
        var shared: [WorkspaceInfo] = []
        var canCreateWorkspaces = false
        var createWorkspaceFailure: ClientError?
        var inviteFailure: ClientError?
        var acceptFailure: ClientError?
        var createdWorkspaces: [String] = []
        /// The Workspace each Drive was made in, `nil` for the personal one, in order.
        var createdIn: [String?] = []
        var invitedMembers: [(workspaceId: String, email: String)] = []
        /// The invitations waiting for the account.
        var invitations: [InvitationInfo] = []
        var acceptedInvitations: [String] = []
        var declinedInvitations: [String] = []
        /// How many times the Drives were listed.
        var driveLists = 0

        /// The account's Drives as this Mac sees them now.
        func listed(_ drives: [DriveInfo], unopened: UInt32 = 0) -> DriveList {
            DriveList(
                drives: drives, unopened: unopened, workspaces: [FakeClient.personal] + shared,
                canCreateWorkspaces: canCreateWorkspaces, invitations: invitations)
        }
    }

    /// The personal Workspace of the account the fake signs in as.
    static let personal = WorkspaceInfo(id: "user_test", name: nil, personal: true, admin: true)

    /// When every Agent the fake makes was made.
    static let agentMadeAt = Date(timeIntervalSince1970: 1_780_000_000)

    /// The Recovery Key the fake gives the account's Master Key when it makes one.
    static let key = RecoveryKey(
        words: """
            abandon ability able about above absent absorb abstract absurd abuse access accident \
            account accuse achieve acid acoustic acquire across act action actor actress actual
            """.split(separator: " ").map(String.init),
        code: "000G-40R4-0M30-E209-185G-R38E-1W81-24GK-2GAH-C5RR-34D1-P70X-3RFP-63ED")

    /// Another account's Recovery Key.
    static let someoneElses = RecoveryKey(
        words: Array(repeating: "zoo", count: 23) + ["wrong"],
        code: "ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ-ZZZZ")

    static let signInPage = "https://clerk.slashfs.invalid/oauth/authorize?state=1"

    private let state = OSAllocatedUnfairLock(initialState: State())

    init(account: Account? = nil) {
        state.withLock { $0.account = .success(account) }
    }

    // MARK: What the test sets

    func failReadingTheAccount(with error: ClientError) {
        state.withLock { $0.account = .failure(error) }
    }

    func failBeginningSignIn(with error: ClientError) {
        state.withLock { $0.signInPage = .failure(error) }
    }

    func failSigningOut(with error: ClientError) {
        state.withLock { $0.signOut = .failure(error) }
    }

    /// Whether the Client says to remind the user to copy their Recovery Key.
    func reminds(_ reminds: Bool) {
        state.withLock { $0.reminds = reminds }
    }

    func failRemindingOfTheRecoveryKey(with error: ClientError) {
        state.withLock { $0.remindFailure = error }
    }

    func failRecovering(with error: ClientError) {
        state.withLock { $0.recoverFailure = error }
    }

    func failReadingTheRecoveryKey(with error: ClientError) {
        state.withLock { $0.recoveryKeyFailure = error }
    }

    /// This Mac's Keychain loses the Master Key.
    func loseTheMasterKey() {
        state.withLock { $0.keptKey = nil }
    }

    /// Makes `beginSignIn()` wait until `letSignInBegin()`.
    func holdBeginningSignIn() {
        state.withLock { $0.holdsBeginning = true }
    }

    func letSignInBegin() {
        let beginning = state.withLock { state in
            defer { state.beginning = nil }
            return state.beginning
        }
        beginning?.resume()
    }

    /// The browser comes back to the waiting sign-in with `outcome`.
    func browserComesBack(with outcome: Result<Account, ClientError>) {
        let waiting = state.withLock { state in
            defer { state.waiting = nil }
            return state.waiting
        }
        state.withLock { $0.isListening = false }
        waiting?.resume(with: outcome.mapError { $0 })
    }

    /// The account has `drives`, and this Mac opens them.
    func have(_ drives: [DriveInfo], unopened: UInt32 = 0) {
        state.withLock { state in
            state.drives = .success(state.listed(drives, unopened: unopened))
            state.accountDrives = drives
            state.keptKey = Self.key
            state.accountKey = Self.key
        }
    }

    /// The account has `drives` under the Master Key `key` stands for, which this Mac doesn't
    /// keep, as on a second Mac without iCloud Keychain.
    func accountHas(_ drives: [DriveInfo], key: RecoveryKey = FakeClient.key) {
        state.withLock { state in
            state.drives = .success(state.listed([], unopened: UInt32(drives.count)))
            state.accountDrives = drives
            state.accountKey = key
            state.keptKey = nil
        }
    }

    /// iCloud Keychain brings this Mac the account's Master Key, so it opens the Drives.
    func masterKeyArrives() {
        state.withLock { state in
            state.keptKey = state.accountKey
            state.drives = .success(state.listed(state.accountDrives))
        }
    }

    /// Drive `id`'s last run quit with `bytes` it never uploaded, and kept the record.
    func lostOnLastRun(_ id: String, bytes: UInt64) {
        state.withLock { $0.lostPending[id] = bytes }
    }

    func failCreatingDrives(with error: ClientError) {
        state.withLock { $0.createFailure = error }
    }

    func failListingDrives(with error: ClientError) {
        state.withLock { $0.drives = .failure(error) }
    }

    func failMounting(_ id: String, with error: ClientError) {
        state.withLock { $0.mountFailures[id] = error }
    }

    func failUnmounting(_ id: String, with error: ClientError) {
        state.withLock { $0.unmountFailures[id] = error }
    }

    /// Makes `unmountAll()` wait until `letUnmountingAllFinish()`, as it does while Drives
    /// upload what they have left.
    func holdUnmountingAll() {
        state.withLock { $0.holdsUnmountingAll = true }
    }

    /// Makes `unmountAll()` keep waiting after `discardPending()`, until
    /// `letUnmountingAllFinish()`.
    func holdUnmountingAllAfterDiscarding() {
        state.withLock { $0.holdsAfterDiscarding = true }
    }

    func letUnmountingAllFinish() {
        let waiting = state.withLock { state in
            defer { state.unmountingAll = nil }
            return state.unmountingAll
        }
        waiting?.resume()
    }

    /// The Client's mount of Drive `id` is now as `report` says, and the listener hears it.
    func report(
        _ id: String, _ mountState: MountState, pendingBytes: UInt64 = 0, pending: Bool = false,
        lastCommitAt: Date? = nil
    ) {
        let report = MountReport(
            driveId: id, mountpoint: "/Users/ada/slashfs/\(id)", state: mountState,
            pendingBytes: pendingBytes, pending: pending, lastCommitAt: lastCommitAt)
        let (listener, reports) = state.withLock { state in
            state.reports[id] = report
            return (state.listener, state.reports.values.sorted { $0.driveId < $1.driveId })
        }
        listener?.mountsChanged(mounts: reports)
    }

    /// The Admin has `agents` already.
    func haveAgents(_ agents: [AgentInfo]) {
        state.withLock { $0.agents = agents }
    }

    func failListingAgents(with error: ClientError?) {
        state.withLock { $0.agentsFailure = error }
    }

    func failCreatingAgents(with error: ClientError?) {
        state.withLock { $0.createAgentFailure = error }
    }

    func failRemovingAgents(with error: ClientError?) {
        state.withLock { $0.removeAgentFailure = error }
    }

    /// The account belongs to the shared Workspaces `workspaces`, whose keys this Mac
    /// opens, besides its personal one.
    func belong(to workspaces: [WorkspaceInfo]) {
        state.withLock { $0.shared = workspaces }
    }

    /// Whether the account may make shared Workspaces.
    func allowWorkspaces(_ allowed: Bool) {
        state.withLock { $0.canCreateWorkspaces = allowed }
    }

    func failCreatingWorkspaces(with error: ClientError?) {
        state.withLock { $0.createWorkspaceFailure = error }
    }

    func failInvitingMembers(with error: ClientError?) {
        state.withLock { $0.inviteFailure = error }
    }

    func failAcceptingInvitations(with error: ClientError?) {
        state.withLock { $0.acceptFailure = error }
    }

    /// The invitations waiting for the account, as the Drives list them.
    func invite(_ invitations: [InvitationInfo]) {
        state.withLock { $0.invitations = invitations }
    }

    /// The token the fake gives the `n`th Agent it makes.
    static func token(_ n: Int) -> String { "sfagent1_token\(n)" }

    // MARK: What the test reads

    var isWaitingForBrowser: Bool { state.withLock { $0.waiting != nil } }
    var isBeginningSignIn: Bool { state.withLock { $0.beginning != nil } }
    var isListening: Bool { state.withLock { $0.isListening } }
    var cancels: Int { state.withLock { $0.cancels } }
    var signOuts: Int { state.withLock { $0.signOuts } }
    var mounts: [String] { state.withLock { $0.mounts } }
    var unmounts: [String] { state.withLock { $0.unmounts } }
    var unmountAlls: Int { state.withLock { $0.unmountAlls } }
    var discards: Int { state.withLock { $0.discards } }
    var isWatched: Bool { state.withLock { $0.listener != nil } }
    var calls: [String] { state.withLock { $0.calls } }
    var isUnmountingAll: Bool { state.withLock { $0.unmountingAll != nil } }
    var keptKey: RecoveryKey? { state.withLock { $0.keptKey } }
    var created: [String] { state.withLock { $0.created } }
    var keyReads: Int { state.withLock { $0.keyReads } }
    var copiedCalls: Int { state.withLock { $0.copiedCalls } }
    var recoveries: Int { state.withLock { $0.recoveries } }
    var startCalls: [String] { state.withLock { $0.startCalls } }
    var deadlines: [TimeInterval] { state.withLock { $0.deadlines } }
    var madeAgents: [(name: String, drives: [AgentDriveChoice])] { state.withLock { $0.madeAgents } }
    var removedAgents: [String] { state.withLock { $0.removedAgents } }
    var agentLists: Int { state.withLock { $0.agentLists } }
    var createdWorkspaces: [String] { state.withLock { $0.createdWorkspaces } }
    var createdIn: [String?] { state.withLock { $0.createdIn } }
    var invitedMembers: [(workspaceId: String, email: String)] {
        state.withLock { $0.invitedMembers }
    }
    var acceptedInvitations: [String] { state.withLock { $0.acceptedInvitations } }
    var declinedInvitations: [String] { state.withLock { $0.declinedInvitations } }
    var driveLists: Int { state.withLock { $0.driveLists } }

    // MARK: SlashfsClient

    func account() async throws -> Account? {
        try state.withLock { state in
            state.startCalls.append("account")
            return state.account
        }.get()
    }

    func beginSignIn() async throws -> String {
        if state.withLock({ $0.holdsBeginning }) {
            await withCheckedContinuation { continuation in
                state.withLock { $0.beginning = continuation }
            }
        }
        let page = try state.withLock { $0.signInPage }.get()
        state.withLock { $0.isListening = true }
        return page
    }

    func finishSignIn() async throws -> Account {
        try await withCheckedThrowingContinuation { continuation in
            state.withLock { $0.waiting = continuation }
        }
    }

    func cancelSignIn() {
        let waiting = state.withLock { state in
            state.cancels += 1
            state.isListening = false
            defer { state.waiting = nil }
            return state.waiting
        }
        waiting?.resume(throwing: ClientError.SignInCancelled)
    }

    func signOut() async throws {
        try state.withLock { state in
            state.signOuts += 1
            state.calls.append("signOut")
            return state.signOut
        }.get()
        state.withLock { $0.account = .success(nil) }
    }

    func drives() async throws -> DriveList {
        try state.withLock { state in
            state.driveLists += 1
            // The Workspaces as they are now, whenever the test set them.
            return state.drives.map { state.listed($0.drives, unopened: $0.unopened) }
        }.get()
    }

    func createDrive(name: String, workspaceId: String?) async throws -> DriveInfo {
        try state.withLock { state in
            if let failure = state.createFailure { throw failure }
            if name.isEmpty { throw ClientError.DriveNameInvalid(problem: .empty) }
            if state.keptKey == nil, !state.accountDrives.isEmpty {
                throw ClientError.NeedsRecoveryKey
            }
            if state.accountDrives.contains(where: { $0.name == name }) {
                throw ClientError.DriveNameTaken
            }
            if state.accountDrives.isEmpty {
                state.keptKey = state.keptKey ?? FakeClient.key
                state.accountKey = state.keptKey
            }
            let drive = DriveInfo(
                id: name.lowercased(), name: name, workspaceId: workspaceId ?? FakeClient.personal.id)
            state.accountDrives.append(drive)
            state.drives = .success(state.listed(state.accountDrives))
            state.created.append(name)
            state.createdIn.append(workspaceId)
            return drive
        }
    }

    func recover(recoveryKey: String) async throws -> DriveList {
        try state.withLock { state in
            state.recoveries += 1
            if let failure = state.recoverFailure { throw failure }
            let text = recoveryKey.trimmingCharacters(in: .whitespacesAndNewlines)
            let words = text.split(whereSeparator: \.isWhitespace).map { $0.lowercased() }
            let isCode = text.contains("-")
            if !isCode, words.count != 24 {
                throw ClientError.RecoveryKeyInvalid(problem: .wordCount(found: UInt32(words.count)))
            }
            guard !state.accountDrives.isEmpty, let account = state.accountKey else {
                throw ClientError.NothingToRecover
            }
            let matches =
                isCode ? text.uppercased() == account.code : words == account.words
            guard matches else { throw ClientError.WrongRecoveryKey }
            state.keptKey = account
            let list = state.listed(state.accountDrives)
            state.drives = .success(list)
            return list
        }
    }

    func recoveryKey() async throws -> RecoveryKey? {
        try state.withLock { state in
            state.keyReads += 1
            if let failure = state.recoveryKeyFailure { throw failure }
            return state.keptKey
        }
    }

    func markRecoveryKeyCopied() async throws {
        state.withLock { state in
            state.copiedCalls += 1
            state.reminds = false
        }
    }

    func remindsOfRecoveryKey() async throws -> Bool {
        try state.withLock { state in
            if let failure = state.remindFailure { throw failure }
            return state.reminds
        }
    }

    func mount(driveId: String) async throws {
        let failure = state.withLock { state in
            state.mounts.append(driveId)
            state.startCalls.append("mount:\(driveId)")
            return state.mountFailures[driveId]
        }
        if let failure { throw failure }
        report(driveId, .mounting)
    }

    func unmount(driveId: String) async throws {
        let failure = state.withLock { state in
            state.unmounts.append(driveId)
            return state.unmountFailures[driveId]
        }
        if let failure { throw failure }
        report(driveId, .unmounted)
    }

    func unmountAll() async {
        let running = state.withLock { state in
            state.unmountAlls += 1
            state.calls.append("unmountAll")
            return state.reports.values.filter { $0.state != .unmounted }.map(\.driveId)
        }
        if state.withLock({ $0.holdsUnmountingAll }) {
            await withCheckedContinuation { continuation in
                state.withLock { $0.unmountingAll = continuation }
            }
        }
        let discarded = state.withLock { state in
            defer { state.discarded = false }
            return state.discarded
        }
        for id in running.sorted() {
            report(id, discarded ? .failed(detail: "changes were lost: they were discarded") : .unmounted)
        }
    }

    func discardPending() {
        let waiting: CheckedContinuation<Void, Never>? = state.withLock { state in
            state.discards += 1
            state.calls.append("discardPending")
            state.discarded = true
            guard !state.holdsAfterDiscarding else { return nil }
            defer { state.unmountingAll = nil }
            return state.unmountingAll
        }
        // Giving up on what is left ends the wait, as it does in the Client.
        waiting?.resume()
    }

    func clearDeadMounts() async throws {
        state.withLock { $0.startCalls.append("clearDeadMounts") }
    }

    func takeLostPending(driveId: String) async throws -> UInt64? {
        state.withLock { state in
            state.startCalls.append("takeLostPending:\(driveId)")
            return state.lostPending.removeValue(forKey: driveId)
        }
    }

    func giveUpPendingAfter(within: TimeInterval) {
        state.withLock { state in
            state.deadlines.append(within)
            state.calls.append("giveUpPendingAfter")
        }
    }

    func watchMounts(listener: any MountListener) throws {
        let reports = state.withLock { state in
            state.listener = listener
            return state.reports.values.sorted { $0.driveId < $1.driveId }
        }
        listener.mountsChanged(mounts: reports)
    }

    func agents() async throws -> [AgentInfo] {
        try state.withLock { state in
            state.agentLists += 1
            if let failure = state.agentsFailure { throw failure }
            return state.agents
        }
    }

    func createAgent(name: String, drives: [AgentDriveChoice]) async throws -> CreatedAgent {
        try state.withLock { state in
            if let failure = state.createAgentFailure { throw failure }
            if name.isEmpty { throw ClientError.AgentNameInvalid(problem: .empty) }
            if drives.isEmpty { throw ClientError.AgentNeedsDrives }
            state.madeAgents.append((name, drives))
            let n = state.madeAgents.count
            let names = Dictionary(
                state.accountDrives.map { ($0.id, $0.name) }, uniquingKeysWith: { a, _ in a })
            let agent = AgentInfo(
                id: "agent\(n)", workspaceId: "user_test", name: name,
                drives: drives.map {
                    AgentDriveInfo(driveId: $0.driveId, name: names[$0.driveId], access: $0.access)
                },
                createdAt: Self.agentMadeAt.addingTimeInterval(TimeInterval(n)), lastConnectedAt: nil)
            state.agents.append(agent)
            return CreatedAgent(agent: agent, token: Self.token(n))
        }
    }

    func createWorkspace(name: String) async throws -> WorkspaceInfo {
        try state.withLock { state in
            if let failure = state.createWorkspaceFailure { throw failure }
            if name.isEmpty { throw ClientError.WorkspaceNameInvalid(problem: .empty) }
            guard state.canCreateWorkspaces else { throw ClientError.WorkspacesOff }
            state.createdWorkspaces.append(name)
            let workspace = WorkspaceInfo(
                id: "org_\(state.createdWorkspaces.count)", name: name, personal: false, admin: true)
            state.shared.append(workspace)
            state.drives = .success(state.listed(state.accountDrives))
            return workspace
        }
    }

    func inviteMember(workspaceId: String, email: String) async throws {
        try state.withLock { state in
            if let failure = state.inviteFailure { throw failure }
            guard state.shared.contains(where: { $0.id == workspaceId && $0.admin }) else {
                throw ClientError.NotAdmin
            }
            state.invitedMembers.append((workspaceId, email))
        }
    }

    func acceptInvitation(workspaceId: String) async throws {
        try state.withLock { state in
            if let failure = state.acceptFailure { throw failure }
            guard state.invitations.contains(where: { $0.workspaceId == workspaceId }) else {
                throw ClientError.InvitationNotFound
            }
            state.acceptedInvitations.append(workspaceId)
            state.invitations.removeAll { $0.workspaceId == workspaceId }
        }
    }

    func declineInvitation(workspaceId: String) async throws {
        state.withLock { state in
            state.declinedInvitations.append(workspaceId)
            state.invitations.removeAll { $0.workspaceId == workspaceId }
        }
    }

    func removeAgent(workspaceId: String, agentId: String) async throws {
        try state.withLock { state in
            if let failure = state.removeAgentFailure { throw failure }
            state.removedAgents.append(agentId)
            state.agents.removeAll { $0.id == agentId && $0.workspaceId == workspaceId }
        }
    }
}

/// An owner check that answers as the test says, and counts how often it was asked.
@MainActor
final class FakeOwnerCheck: OwnerCheck {
    var answer: Result<Bool, ClientError> = .success(true)
    private(set) var reasons: [String] = []

    func confirm(reason: String) async throws -> Bool {
        reasons.append(reason)
        return try answer.get()
    }
}

/// The pasteboard, as Copy fills it.
@MainActor
final class FakePasteboard {
    private(set) var copied: [String] = []

    func copy(_ text: String) {
        copied.append(text)
    }
}

/// Toggles kept in memory, as they would be in the user defaults between launches.
@MainActor
final class MemoryToggles: MountToggles {
    var driveIDs: Set<String>

    init(_ driveIDs: Set<String> = []) {
        self.driveIDs = driveIDs
    }
}

/// Onboarding progress kept in memory, as it would be in the user defaults between
/// launches.
@MainActor
final class MemoryOnboarding: OnboardingProgressStore {
    var progress: OnboardingProgress?

    init(_ progress: OnboardingProgress? = nil) {
        self.progress = progress
    }
}

/// Waits, yielding to other tasks, until `condition` holds, for up to two seconds.
@MainActor
func waitUntil(_ condition: @MainActor () -> Bool) async throws {
    let deadline = ContinuousClock.now + .seconds(2)
    while !condition() {
        guard ContinuousClock.now < deadline else {
            Issue.record("timed out waiting for a condition")
            return
        }
        try await Task.sleep(for: .milliseconds(5))
    }
}
