import Foundation

/// Where setting slashfs up stands, as the setup window shows it (SPEC §5.8). The two paths
/// are: sign in, choose, name the first Drive, read the Recovery Phrase, retype 3 of its
/// words, read about the network-volume prompt, and mount; or sign in, choose, enter the
/// Recovery Phrase, pick Drives, read about the prompt, and mount.
public enum OnboardingStep: Equatable, Sendable {
    /// Nobody is signed in. ``MenuModel/signIn`` says how a sign-in is going.
    case signIn
    /// "Create a Drive" (a first Mac) or "Enter Recovery Phrase" (another Mac).
    case choose
    /// Naming the first Drive.
    case nameDrive
    /// The Recovery Phrase's 24 words, shown until the user has retyped some of them.
    case recoveryPhrase([String])
    /// Retyping the words at these positions, counted from 0, in order.
    case retype(positions: [Int])
    /// Entering the Recovery Phrase of the account's Master Key.
    case enterPhrase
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
/// holds Drive IDs, which are public, and never a name or a word of the Recovery Phrase.
public enum OnboardingProgress: Codable, Equatable, Sendable {
    case naming
    case enteringPhrase
    /// The Drive is made and the Recovery Phrase is showing.
    case showingPhrase(driveID: String)
    case retyping(driveID: String)
    /// The Recovery Phrase is kept on this Mac, and the user picks Drives.
    case pickingDrives
    case explainingPrompt(driveIDs: [String])
    case opening(driveIDs: [String])

    /// The Drives this progress names, once setup has made or picked them.
    var driveIDs: [String]? {
        switch self {
        case .naming, .enteringPhrase, .pickingDrives: nil
        case .showingPhrase(let id), .retyping(let id): [id]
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
    /// The account has Drives this Mac can't open without the Recovery Phrase.
    case needsRecoveryPhrase
    /// The account has no Drives for a Recovery Phrase to open.
    case nothingToRecover
    /// The text is not a Recovery Phrase. It holds the Client's detail.
    case phraseInvalid(String)
    /// The phrase opens none of the account's Drives, so nothing was kept.
    case phraseOpensNoDrives
    /// These retyped words, numbered from 1, don't match the phrase.
    case wrongWords([Int])
    /// This Mac no longer keeps the Master Key whose phrase setup was showing.
    case phraseUnavailable
    /// The Drive named `drive` didn't mount. It holds the Client's detail.
    case mountFailed(drive: String, String)
    /// Anything else. It holds the Client's detail.
    case failed(String)

    init(_ error: any Error) {
        self =
            switch error as? ClientError {
            case .DriveNameInvalid(let problem): .nameInvalid(problem)
            case .DriveNameTaken: .nameTaken
            case .NeedsRecoveryPhrase: .needsRecoveryPhrase
            case .NothingToRecover: .nothingToRecover
            case .RecoveryPhraseInvalid(let detail): .phraseInvalid(detail)
            case .RecoveryPhraseOpensNoDrives: .phraseOpensNoDrives
            case .Failed(let detail): .failed(detail)
            case .SignInCancelled, .SignInTimedOut, .SignInDeclined, nil:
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
        case .needsRecoveryPhrase: String(localized: "Your account already has Drives")
        case .nothingToRecover: String(localized: "Your account has no Drives yet")
        case .phraseInvalid: String(localized: "That isn’t a Recovery Phrase")
        case .phraseOpensNoDrives: String(localized: "That phrase doesn’t open your Drives")
        case .wrongWords(let numbers) where numbers.count == 1:
            String(localized: "Word \(numbers[0]) doesn’t match")
        case .wrongWords(let numbers):
            String(
                localized:
                    "Words \(numbers.map(String.init).formatted(.list(type: .and))) don’t match")
        case .phraseUnavailable: String(localized: "This Mac no longer has your Recovery Phrase")
        case .mountFailed(let drive, _): String(localized: "Couldn’t mount \(drive)")
        case .failed: String(localized: "slashfs couldn’t do that")
        }
    }

    /// What to do about it, or the Client's detail.
    public var detail: String? {
        switch self {
        case .nameInvalid, .nameTaken: nil
        case .needsRecoveryPhrase:
            String(localized: "Enter your Recovery Phrase to open them on this Mac.")
        case .nothingToRecover:
            String(localized: "Create a Drive instead. You get your Recovery Phrase then.")
        case .phraseInvalid(let detail):
            Self.sentence(detail) + " " + String(localized: "Nothing was stored.")
        case .phraseOpensNoDrives:
            String(localized: "Nothing was stored. Check each word and try again.")
        case .wrongWords:
            String(localized: "Check them against the copy you wrote down.")
        case .phraseUnavailable:
            String(localized: "Enter your Recovery Phrase to open your Drives on this Mac.")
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
