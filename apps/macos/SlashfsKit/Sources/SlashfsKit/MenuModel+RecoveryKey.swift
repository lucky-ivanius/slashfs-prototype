import Foundation

@MainActor
public protocol OwnerCheck: AnyObject {
    /// Asks for the Mac's login password or Touch ID. `false` when the user cancels, and throws
    /// when the Mac can't ask
    func confirm(reason: String) async throws -> Bool
}

public enum RecoveryKeyForm: Equatable, Sendable {
    case words
    case code
}

extension MenuModel {
    public var canShowRecoveryKey: Bool {
        guard client != nil, case .signedIn = signIn, onboarding == nil, !isQuitting, leaving == nil
        else { return false }
        return true
    }

    /// Shows the Recovery Key only after the owner check passes. Cancelling shows nothing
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

    /// Copies one form and records that the user has a copy, so no Mac reminds them again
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
        try? await client?.markRecoveryKeyCopied()
    }

    public func hideRecoveryKey() {
        recoveryKey = nil
        copiedRecoveryKey = nil
    }

    public func refreshRecoveryKeyReminder() async {
        guard let client else { return }
        await refreshRecoveryKeyReminder(with: client)
    }

    func refreshRecoveryKeyReminderOnceMounted() {
        guard let client, !askedReminderSinceMount, mounts.values.contains(where: \.isMounted)
        else { return }
        askedReminderSinceMount = true
        Task { await refreshRecoveryKeyReminder(with: client) }
    }

    func refreshRecoveryKeyReminder(with client: any SlashfsClient) async {
        guard let reminds = try? await client.remindsOfRecoveryKey() else { return }
        guard case .signedIn = signIn else { return }
        remindsOfRecoveryKey = reminds
    }

    var recoveryKeyReminderEntries: [MenuEntry] {
        guard remindsOfRecoveryKey, onboarding == nil else { return [] }
        return [.button(String(localized: "Copy Your Recovery Key…"), .showRecoveryKey)]
    }

    public var recoveryKeyDetail: String {
        remindsOfRecoveryKey
            ? String(localized: "Not copied yet. Keep a copy in case you lose this Mac.")
            : String(localized: "Your Master Key, as 24 words and as a code")
    }

    public var recoveryKeyProblemLines: [String] {
        switch problem {
        case .recoveryKeyNotOnThisMac, .showRecoveryKeyFailed: problemLines
        default: []
        }
    }
}
