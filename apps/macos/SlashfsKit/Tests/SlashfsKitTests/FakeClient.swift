import Foundation
import Testing
import os
import SlashfsKit

/// A Client with no Keychain and no browser. A test sets what each call returns, and holds
/// a sign-in open until it says how the browser came back.
final class FakeClient: SlashfsClient, Sendable {
    private struct State {
        var account: Result<Account?, ClientError> = .success(nil)
        var signInPage: Result<String, ClientError> = .success(FakeClient.signInPage)
        var signOut: Result<Void, ClientError> = .success(())
        var removeDevice: Result<Void, ClientError> = .success(())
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
        var takeOverFailures: [String: ClientError] = [:]
        var takeOvers: [String] = []
        var takeOverCancels: [String] = []
        var unmountAlls = 0
        var discards = 0
        /// Whether `discardPending()` gave up on what the Drives being unmounted had left.
        var discarded = false
        /// Whether `unmountAll()` keeps waiting after `discardPending()`, as when letting go
        /// of the Writer Leases waits for a Relayer that can't be reached.
        var holdsAfterDiscarding = false
        var listener: (any MountListener)?
        /// Every mount the Client keeps, as the listener last heard.
        var reports: [String: MountReport] = [:]
        /// The order of the calls that matter to Sign Out and Quit.
        var calls: [String] = []
        /// Whether `unmountAll()` waits for `letUnmountingAllFinish()`.
        var holdsUnmountingAll = false
        var unmountingAll: CheckedContinuation<Void, Never>?
        /// The Recovery Phrase of the Master Key this Mac keeps, if it keeps one.
        var keptPhrase: String?
        /// The Recovery Phrase of the account's Master Key, once it has one.
        var accountPhrase: String?
        /// Every Drive on the account, whether or not this Mac opens it.
        var accountDrives: [DriveInfo] = []
        var createFailure: ClientError?
        var created: [String] = []
        var phraseReads = 0
        var recoveries = 0
        /// What each Drive's last run quit without uploading, by Drive ID, until taken.
        var lostPending: [String: UInt64] = [:]
        /// The calls a start makes, in order: clearing dead mounts, reading the account,
        /// taking what was lost and mounting.
        var startCalls: [String] = []
        /// Each deadline `giveUpPendingAfter(within:)` set, in seconds.
        var deadlines: [TimeInterval] = []
    }

    /// The phrase the fake gives the account's Master Key when it makes one.
    static let phrase = """
        abandon ability able about above absent absorb abstract absurd abuse access accident \
        account accuse achieve acid acoustic acquire across act action actor actress actual
        """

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

    func failRemovingTheDevice(with error: ClientError) {
        state.withLock { $0.removeDevice = .failure(error) }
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
            state.drives = .success(DriveList(drives: drives, unopened: unopened))
            state.accountDrives = drives
            state.keptPhrase = Self.phrase
            state.accountPhrase = Self.phrase
        }
    }

    /// The account has `drives` under the Master Key `phrase` spells, which this Mac doesn't
    /// keep, as on a second Mac.
    func accountHas(_ drives: [DriveInfo], phrase: String = FakeClient.phrase) {
        state.withLock { state in
            state.drives = .success(DriveList(drives: [], unopened: UInt32(drives.count)))
            state.accountDrives = drives
            state.accountPhrase = phrase
            state.keptPhrase = nil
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

    func failTakingOver(_ id: String, with error: ClientError) {
        state.withLock { $0.takeOverFailures[id] = error }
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
        lastCommitAt: Date? = nil, headAsOf: Date? = nil, takeOverFailure: String? = nil
    ) {
        let report = MountReport(
            driveId: id, mountpoint: "/Users/ada/slashfs/\(id)", state: mountState,
            pendingBytes: pendingBytes, pending: pending, lastCommitAt: lastCommitAt,
            headAsOf: headAsOf, takeOverFailure: takeOverFailure)
        let (listener, reports) = state.withLock { state in
            state.reports[id] = report
            return (state.listener, state.reports.values.sorted { $0.driveId < $1.driveId })
        }
        listener?.mountsChanged(mounts: reports)
    }

    // MARK: What the test reads

    var isWaitingForBrowser: Bool { state.withLock { $0.waiting != nil } }
    var isBeginningSignIn: Bool { state.withLock { $0.beginning != nil } }
    var isListening: Bool { state.withLock { $0.isListening } }
    var cancels: Int { state.withLock { $0.cancels } }
    var signOuts: Int { state.withLock { $0.signOuts } }
    var mounts: [String] { state.withLock { $0.mounts } }
    var unmounts: [String] { state.withLock { $0.unmounts } }
    var takeOvers: [String] { state.withLock { $0.takeOvers } }
    var takeOverCancels: [String] { state.withLock { $0.takeOverCancels } }
    var unmountAlls: Int { state.withLock { $0.unmountAlls } }
    var discards: Int { state.withLock { $0.discards } }
    var isWatched: Bool { state.withLock { $0.listener != nil } }
    var calls: [String] { state.withLock { $0.calls } }
    var isUnmountingAll: Bool { state.withLock { $0.unmountingAll != nil } }
    var keptPhrase: String? { state.withLock { $0.keptPhrase } }
    var created: [String] { state.withLock { $0.created } }
    var phraseReads: Int { state.withLock { $0.phraseReads } }
    var recoveries: Int { state.withLock { $0.recoveries } }
    var startCalls: [String] { state.withLock { $0.startCalls } }
    var deadlines: [TimeInterval] { state.withLock { $0.deadlines } }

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

    func removeDevice() async throws {
        try state.withLock { state in
            state.calls.append("removeDevice")
            return state.removeDevice
        }.get()
        state.withLock { state in
            state.account = .success(nil)
            state.keptPhrase = nil
            state.drives = .success(DriveList(drives: [], unopened: UInt32(state.accountDrives.count)))
        }
    }

    func drives() async throws -> DriveList {
        try state.withLock { $0.drives }.get()
    }

    func createDrive(name: String) async throws -> CreatedDrive {
        try state.withLock { state in
            if let failure = state.createFailure { throw failure }
            if name.isEmpty { throw ClientError.DriveNameInvalid(problem: .empty) }
            if state.keptPhrase == nil, !state.accountDrives.isEmpty {
                throw ClientError.NeedsRecoveryPhrase
            }
            if state.accountDrives.contains(where: { $0.name == name }) {
                throw ClientError.DriveNameTaken
            }
            let first = state.accountDrives.isEmpty
            if first {
                state.keptPhrase = state.keptPhrase ?? FakeClient.phrase
                state.accountPhrase = state.keptPhrase
            }
            let drive = DriveInfo(id: name.lowercased(), name: name)
            state.accountDrives.append(drive)
            state.drives = .success(DriveList(drives: state.accountDrives, unopened: 0))
            state.created.append(name)
            return CreatedDrive(drive: drive, recoveryPhrase: first ? state.keptPhrase : nil)
        }
    }

    func recover(phrase: String) async throws -> DriveList {
        try state.withLock { state in
            state.recoveries += 1
            let words = phrase.split(whereSeparator: \.isWhitespace).map { $0.lowercased() }
            guard words.count == 24 else {
                throw ClientError.RecoveryPhraseInvalid(
                    detail: "it has \(words.count) words, but a Recovery Phrase has 24")
            }
            guard !state.accountDrives.isEmpty else { throw ClientError.NothingToRecover }
            guard words.joined(separator: " ") == state.accountPhrase else {
                throw ClientError.RecoveryPhraseOpensNoDrives
            }
            state.keptPhrase = state.accountPhrase
            let list = DriveList(drives: state.accountDrives, unopened: 0)
            state.drives = .success(list)
            return list
        }
    }

    func recoveryPhrase() async throws -> String? {
        state.withLock { state in
            state.phraseReads += 1
            return state.keptPhrase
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

    func takeOver(driveId: String) async throws {
        let (failure, report) = state.withLock { state in
            state.takeOvers.append(driveId)
            return (state.takeOverFailures[driveId], state.reports[driveId])
        }
        if let failure { throw failure }
        // The read-only mount keeps serving, and keeps its Head's time, while it waits.
        self.report(driveId, .takingOver, headAsOf: report?.headAsOf)
    }

    func cancelTakeOver(driveId: String) throws {
        let report = state.withLock { state in
            state.takeOverCancels.append(driveId)
            return state.reports[driveId]
        }
        guard report?.state == .takingOver else { return }
        self.report(driveId, .readOnly(reason: .heldElsewhere), headAsOf: report?.headAsOf)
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

    func clearDeadMounts() async throws -> UInt32 {
        state.withLock { $0.startCalls.append("clearDeadMounts") }
        return 0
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
