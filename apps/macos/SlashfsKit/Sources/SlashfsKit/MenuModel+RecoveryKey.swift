import Foundation

/// Asks the person at the Mac to prove they own it, with the Mac's login password or Touch
/// ID, before the app shows the Recovery Key (SPEC §5.8, §10). The app implements it with
/// LocalAuthentication; tests use a fake.
@MainActor
public protocol OwnerCheck: AnyObject {
    /// Whether the owner confirmed, giving `reason` as why the app asks. `false` when they
    /// cancel. Throws when the Mac can't ask, as with no password set.
    func confirm(reason: String) async throws -> Bool
}

/// One of the two forms of the Recovery Key, each with its own Copy button.
public enum RecoveryKeyForm: Equatable, Sendable {
    /// The 24 words, separated by single spaces.
    case words
    /// The code, in groups of 4 characters separated by dashes.
    case code
}

// MARK: - Show Recovery Key

extension MenuModel {
    /// Whether "Show Recovery Key" can run now: this Mac is signed in and set up, and isn't
    /// quitting or signing out.
    public var canShowRecoveryKey: Bool {
        guard client != nil, case .signedIn = signIn, onboarding == nil, !isQuitting, leaving == nil
        else { return false }
        return true
    }

    /// Shows the Recovery Key in its window, once the owner of the Mac confirms with the
    /// login password or Touch ID. Cancelling shows nothing and says nothing.
    public func showRecoveryKey() async {
        guard let client, canShowRecoveryKey, !isShowingRecoveryKey else { return }
        isShowingRecoveryKey = true
        defer { isShowingRecoveryKey = false }
        problem = nil
        do {
            guard let ownerCheck else {
                throw ClientError.Failed(detail: "this Mac can't check who is using it")
            }
            guard try await ownerCheck.confirm(reason: String(localized: "show your Recovery Key"))
            else { return }
            guard let key = try await client.recoveryKey() else {
                problem = .recoveryKeyNotOnThisMac
                return
            }
            recoveryKey = key
            copiedRecoveryKey = nil
            recoveryKeyWindowRequests += 1
        } catch {
            problem = .showRecoveryKeyFailed(Self.detail(of: error))
        }
    }

    /// Copies one form of the Recovery Key that shows, and records that the user has a copy,
    /// so the reminder stops on every Mac.
    public func copyRecoveryKey(_ form: RecoveryKeyForm) async {
        guard let key = recoveryKey else { return }
        let text =
            switch form {
            case .words: key.words.joined(separator: " ")
            case .code: key.code
            }
        copy(text)
        copiedRecoveryKey = form
        remindsOfRecoveryKey = false
        // Only the reminder rests on this, and the next launch asks again.
        try? await client?.markRecoveryKeyCopied()
    }

    /// Forgets the Recovery Key that shows, as when its window closes.
    public func hideRecoveryKey() {
        recoveryKey = nil
        copiedRecoveryKey = nil
    }

    /// Asks the Client again whether to remind the user to copy their Recovery Key, as when
    /// Settings opens, since another Mac may have opened a Drive meanwhile.
    public func refreshRecoveryKeyReminder() async {
        guard let client else { return }
        await refreshRecoveryKeyReminder(with: client)
    }

    /// Asks the reminder again once this run's first mount is up: mounting records this
    /// Mac's device ID, which the answer counts.
    func refreshRecoveryKeyReminderOnceMounted() {
        guard let client, !askedReminderSinceMount, mounts.values.contains(where: \.isMounted)
        else { return }
        askedReminderSinceMount = true
        Task { await refreshRecoveryKeyReminder(with: client) }
    }

    /// Asks the Client whether to remind the user to copy their Recovery Key. A failure
    /// leaves the reminder as it was.
    func refreshRecoveryKeyReminder(with client: any SlashfsClient) async {
        guard let reminds = try? await client.remindsOfRecoveryKey() else { return }
        guard case .signedIn = signIn else { return }
        remindsOfRecoveryKey = reminds
    }

    /// The reminder in the menu, while this Mac is set up and only it has opened the
    /// account's Drives.
    var recoveryKeyReminderEntries: [MenuEntry] {
        guard remindsOfRecoveryKey, onboarding == nil else { return [] }
        return [.button(String(localized: "Copy Your Recovery Key…"), .showRecoveryKey)]
    }

    /// What Settings says under "Recovery Key".
    public var recoveryKeyDetail: String {
        remindsOfRecoveryKey
            ? String(localized: "Not copied yet. Keep a copy in case you lose this Mac.")
            : String(localized: "Your Master Key, as 24 words and as a code")
    }

    /// The lines Settings shows when "Show Recovery Key" failed, or none.
    public var recoveryKeyProblemLines: [String] {
        switch problem {
        case .recoveryKeyNotOnThisMac, .showRecoveryKeyFailed: problemLines
        default: []
        }
    }
}
