import Foundation

/// Where setting slashfs up stands, as the setup window shows it (SPEC §5.8, ADR-0019). It
/// shows nothing about the Recovery Key unless it needs one. A new account signs in, names its first Drive, reads about the
/// network-volume prompt, and mounts it. A Mac whose Keychain already has the Master Key,
/// through iCloud Keychain, signs in, picks Drives, reads about the prompt, and mounts. A Mac
/// without it, for an account that is set up, enters the Recovery Key first.
public enum OnboardingStep: Equatable, Sendable {
    /// Nobody is signed in. ``MenuModel/signIn`` says how a sign-in is going.
    case signIn
    /// Naming the account's first Drive.
    case nameDrive
    /// Entering the Recovery Key, as the 24 words or the code, on a Mac without the Master
    /// Key.
    case enterRecoveryKey
    /// Picking which of these Drives, by name, to mount. ``MenuModel/pickedDrives`` holds
    /// the picks.
    case pickDrives([DriveInfo])
    /// What macOS asks the first time an app other than Finder opens a file on a Drive.
    case networkPrompt
    /// Mounting the Drives and opening them in Finder.
    case opening
    /// Setup can't go on until ``MenuModel/retryOnboarding()`` works, as when 0G or the
    /// Coordinator can't be reached. ``MenuModel/onboardingProblem`` says why.
    case cantContinue
}

/// How far setup went, kept between launches so a relaunch resumes at the same step. It
/// holds Drive IDs, which are public, and never a name or a key. Naming the first Drive and
/// entering the Recovery Key are not kept: a relaunch works them out again from the Drives.
public enum OnboardingProgress: Codable, Equatable, Sendable {
    /// This Mac opens the account's Drives, and the user picks which to mount.
    case pickingDrives
    case explainingPrompt(driveIDs: [String])
    case opening(driveIDs: [String])

    /// The Drives this progress names, once setup has made or picked them.
    var driveIDs: [String]? {
        switch self {
        case .pickingDrives: nil
        case .explainingPrompt(let ids), .opening(let ids): ids
        }
    }
}

/// Where setup's progress is kept between launches. With none kept, setup is over or has
/// not started.
@MainActor
public protocol OnboardingProgressStore: AnyObject {
    var progress: OnboardingProgress? { get set }
}

/// The progress in the app's user defaults.
@MainActor
public final class DefaultsOnboardingProgress: OnboardingProgressStore {
    private static let key = "onboardingProgress"
    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    public var progress: OnboardingProgress? {
        get {
            // Progress an older build kept, such as a phrase step, reads as none.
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

/// Why a step of setting up, or "New Drive…", didn't go on.
public enum SetupProblem: Equatable, Sendable {
    case nameInvalid(DriveNameProblem)
    case nameTaken
    /// The account has Drives this Mac can't open without the Recovery Key.
    case needsRecoveryKey
    /// The account has no Drives for a Recovery Key to open.
    case nothingToRecover
    /// The text is not a Recovery Key, and this is what is wrong with it. Nothing was kept.
    case recoveryKeyInvalid(RecoveryKeyProblem)
    /// The Recovery Key is another account's, so nothing was kept.
    case wrongRecoveryKey
    /// The Drive named `drive` didn't mount. It holds the Client's detail.
    case mountFailed(drive: String, String)
    /// Anything else. It holds the Client's detail.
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
                .WorkspacesOff, .NotAdmin, .TooManyInvitations, .InvitationNotFound, .AccountNotSetUp,
                nil:
                .failed(String(describing: error))
            }
    }

    /// What went wrong, in a line.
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

    /// What to do about it, or the Client's detail.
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

    /// The Client's English detail as a sentence.
    private static func sentence(_ detail: String) -> String {
        guard let first = detail.first else { return detail }
        let capitalised = first.uppercased() + detail.dropFirst()
        return capitalised.hasSuffix(".") ? capitalised : capitalised + "."
    }
}
