import Foundation

public enum OnboardingStep: Equatable, Sendable {
    case signIn
    case nameDrive
    case enterRecoveryKey
    case pickDrives([DriveInfo])
    case networkPrompt
    case opening
    case cantContinue
}

/// How far setup went, kept between launches. It holds only Drive IDs, which are public,
/// never a name or a key
public enum OnboardingProgress: Codable, Equatable, Sendable {
    case pickingDrives
    case explainingPrompt(driveIDs: [String])
    case opening(driveIDs: [String])

    var driveIDs: [String]? {
        switch self {
        case .pickingDrives: nil
        case .explainingPrompt(let ids), .opening(let ids): ids
        }
    }
}

@MainActor
public protocol OnboardingProgressStore: AnyObject {
    var progress: OnboardingProgress? { get set }
}

@MainActor
public final class DefaultsOnboardingProgress: OnboardingProgressStore {
    private static let key = "onboardingProgress"
    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    public var progress: OnboardingProgress? {
        get {
            defaults.data(forKey: Self.key).flatMap {
                try? JSONDecoder().decode(OnboardingProgress.self, from: $0)
            }
        }
        set {
            if let newValue, let data = try? JSONEncoder().encode(newValue) {
                defaults.set(data, forKey: Self.key)
            } else {
                defaults.removeObject(forKey: Self.key)
            }
        }
    }
}

public enum SetupProblem: Equatable, Sendable {
    case nameInvalid(DriveNameProblem)
    case nameTaken
    case needsRecoveryKey
    case nothingToRecover
    case recoveryKeyInvalid(RecoveryKeyProblem)
    case wrongRecoveryKey
    case mountFailed(drive: String, String)
    case failed(String)

    init(_ error: any Error) {
        self =
            switch error as? ClientError {
            case .DriveNameInvalid(let problem): .nameInvalid(problem)
            case .DriveNameTaken: .nameTaken
            case .NeedsRecoveryKey: .needsRecoveryKey
            case .NothingToRecover: .nothingToRecover
            case .RecoveryKeyInvalid(let problem): .recoveryKeyInvalid(problem)
            case .WrongRecoveryKey: .wrongRecoveryKey
            case .Failed(let detail): .failed(detail)
            case .SignInCancelled, .SignInTimedOut, .SignInDeclined, .AgentNameInvalid,
                .AgentNeedsDrives, .AgentDrivesInSeveralWorkspaces, .WorkspaceNameInvalid,
                .WorkspacesOff, .NotAdmin, nil:
                .failed(String(describing: error))
            }
    }

    public var title: String {
        switch self {
        case .nameInvalid(.empty): String(localized: "Give the Drive a name")
        case .nameInvalid(.tooLong): String(localized: "Use a name of 64 characters or fewer")
        case .nameInvalid(.slash): String(localized: "A Drive name can’t have a “/” in it")
        case .nameInvalid(.leadingDot): String(localized: "A Drive name can’t start with “.”")
        case .nameInvalid(.edgeSpace):
            String(localized: "A Drive name can’t start or end with a space")
        case .nameInvalid(.controlCharacter):
            String(localized: "A Drive name can’t have tabs or line breaks in it")
        case .nameTaken: String(localized: "You already have a Drive with that name")
        case .needsRecoveryKey: String(localized: "Your account already has Drives")
        case .nothingToRecover: String(localized: "Your account has no Drives yet")
        case .recoveryKeyInvalid(.wordCount): String(localized: "That isn’t a Recovery Key")
        case .recoveryKeyInvalid(.unknownWord(let position)):
            String(localized: "Word \(position) isn’t a Recovery Key word")
        case .recoveryKeyInvalid(.wordsDontFit): String(localized: "These words don’t fit together")
        case .recoveryKeyInvalid(.codeLength): String(localized: "That code is the wrong length")
        case .recoveryKeyInvalid(.codeCharacter(let position)):
            String(localized: "Character \(position) can’t be in a Recovery Key")
        case .recoveryKeyInvalid(.codeChecksum): String(localized: "That code has a typo")
        case .wrongRecoveryKey: String(localized: "That Recovery Key isn’t this account’s")
        case .mountFailed(let drive, _): String(localized: "Couldn’t mount \(drive)")
        case .failed: String(localized: "slashfs couldn’t do that")
        }
    }

    public var detail: String? {
        let nothingStored = String(localized: "Nothing was stored.")
        return switch self {
        case .nameInvalid, .nameTaken: nil
        case .needsRecoveryKey:
            String(localized: "Enter your Recovery Key to open them on this Mac.")
        case .nothingToRecover:
            String(localized: "Name your first Drive instead.")
        case .recoveryKeyInvalid(.wordCount(let found)):
            String(localized: "It has \(found) words, but a Recovery Key has 24.") + " " + nothingStored
        case .recoveryKeyInvalid(.unknownWord), .recoveryKeyInvalid(.codeCharacter):
            String(localized: "Check it against your copy.") + " " + nothingStored
        case .recoveryKeyInvalid(.wordsDontFit):
            String(localized: "One of them is mistyped. Check each word against your copy.") + " "
                + nothingStored
        case .recoveryKeyInvalid(.codeLength(let found)):
            String(localized: "It has \(found) characters, but a Recovery Key’s code has 56.") + " "
                + nothingStored
        case .recoveryKeyInvalid(.codeChecksum):
            String(localized: "Check each character against your copy.") + " " + nothingStored
        case .wrongRecoveryKey:
            nothingStored + " "
                + String(localized: "Check that you signed in with the account it belongs to.")
        case .mountFailed(_, let detail), .failed(let detail): Self.sentence(detail)
        }
    }

    private static func sentence(_ detail: String) -> String {
        guard let first = detail.first else { return detail }
        let capitalised = first.uppercased() + detail.dropFirst()
        return capitalised.hasSuffix(".") ? capitalised : capitalised + "."
    }
}
