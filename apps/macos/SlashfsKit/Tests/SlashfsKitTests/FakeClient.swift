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
        /// The `finishSignIn()` waiting for the browser.
        var waiting: CheckedContinuation<Account, any Error>?
        var cancels = 0
        var signOuts = 0
    }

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

    /// The browser comes back to the waiting sign-in with `outcome`.
    func browserComesBack(with outcome: Result<Account, ClientError>) {
        let waiting = state.withLock { state in
            defer { state.waiting = nil }
            return state.waiting
        }
        waiting?.resume(with: outcome.mapError { $0 })
    }

    // MARK: What the test reads

    var isWaitingForBrowser: Bool { state.withLock { $0.waiting != nil } }
    var cancels: Int { state.withLock { $0.cancels } }
    var signOuts: Int { state.withLock { $0.signOuts } }

    // MARK: SlashfsClient

    func account() async throws -> Account? {
        try state.withLock { $0.account }.get()
    }

    func beginSignIn() async throws -> String {
        try state.withLock { $0.signInPage }.get()
    }

    func finishSignIn() async throws -> Account {
        try await withCheckedThrowingContinuation { continuation in
            state.withLock { $0.waiting = continuation }
        }
    }

    func cancelSignIn() {
        let waiting = state.withLock { state in
            state.cancels += 1
            defer { state.waiting = nil }
            return state.waiting
        }
        waiting?.resume(throwing: ClientError.SignInCancelled)
    }

    func signOut() async throws {
        try state.withLock { state in
            state.signOuts += 1
            return state.signOut
        }.get()
        state.withLock { $0.account = .success(nil) }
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
