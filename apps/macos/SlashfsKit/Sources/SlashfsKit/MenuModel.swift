import Foundation
import Observation

/// The state behind the menu bar menu, and the words the menu shows for it. It learns
/// everything through a ``SlashfsClient``.
@MainActor
@Observable
public final class MenuModel {
    /// Whether this Mac is signed in, and how a sign-in is going.
    public internal(set) var signIn: SignInState
    /// What went wrong with the last thing the user asked for, if anything.
    public internal(set) var problem: Problem?
    /// The Drives on the account, once signed in.
    public internal(set) var drives: DrivesState = .notListed
    /// Every mount the Client keeps, running or over, by Drive ID.
    public internal(set) var mounts: [String: MountReport] = [:]
    /// Why the Client refused to mount a Drive, by Drive ID, until it is mounted again.
    public internal(set) var mountFailures: [String: String] = [:]
    /// Why the Client refused to make a Drive writable, by Drive ID, until it is asked
    /// again.
    public internal(set) var takeOverFailures: [String: String] = [:]
    /// Whether the app is unmounting every Drive to quit.
    public internal(set) var isQuitting = false
    /// The Drives toggled on, by Drive ID. They mount at every launch.
    public internal(set) var toggledOn: Set<String>
    /// The step of setting slashfs up the setup window shows, or `nil` once this Mac is set
    /// up.
    public internal(set) var onboarding: OnboardingStep?
    /// Why the last step of setting up didn't go on, if it didn't.
    public internal(set) var onboardingProblem: SetupProblem?
    /// Whether a step of setting up is waiting for the Client.
    public internal(set) var onboardingIsBusy = false
    /// The Drives picked to mount at the end of setting up on another Mac, by Drive ID.
    public internal(set) var pickedDrives: Set<String> = []
    /// Goes up each time the app should show the setup window: at a launch or sign-in that
    /// needs setting up, and from "Continue Setup…".
    public internal(set) var onboardingWindowRequests = 0
    /// Why the last "New Drive…" failed, if it did.
    public internal(set) var newDriveProblem: SetupProblem?
    /// Whether "New Drive…" is making a Drive.
    public internal(set) var isCreatingDrive = false

    @ObservationIgnored let client: (any SlashfsClient)?
    @ObservationIgnored let toggles: (any MountToggles)?
    @ObservationIgnored let keptProgress: (any OnboardingProgressStore)?
    @ObservationIgnored let format: MenuFormat
    @ObservationIgnored let openURL: @MainActor (URL) -> Void
    /// Counts reads and sign-ins, so a call that a newer one replaced, such as a cancelled
    /// sign-in still unwinding, leaves the state alone.
    @ObservationIgnored private var attempts = 0
    /// Whether every Drive is being unmounted, for Quit or Sign Out. The mounts ending then
    /// is not the user unmounting them, and no Drive may mount meanwhile.
    var isUnmountingAll = false
    /// Hears the Client's mount reports, in order, for as long as the app runs.
    @ObservationIgnored var updates: Task<Void, Never>?
    /// The Recovery Phrase's words, only while setup shows them or asks for some of them.
    @ObservationIgnored var phraseWords: [String] = []
    /// The Drives to open in Finder once they are mounted, by Drive ID.
    @ObservationIgnored var opensWhenMounted: Set<String> = []

    /// A model over `client`, which keeps the Drives' toggles in `toggles`, how far setting
    /// up went in `progress`, and words times and sizes with `format`. `openURL` shows a web
    /// page in the default browser, or a folder in Finder.
    public init(
        client: any SlashfsClient, toggles: any MountToggles,
        progress: any OnboardingProgressStore, format: MenuFormat = .current,
        openURL: @escaping @MainActor (URL) -> Void
    ) {
        self.client = client
        self.toggles = toggles
        keptProgress = progress
        self.format = format
        self.openURL = openURL
        signIn = .checking
        toggledOn = toggles.driveIDs
    }

    /// A model for an app whose Client couldn't be made. It offers nothing but Quit.
    public init(unavailable error: any Error) {
        client = nil
        toggles = nil
        keptProgress = nil
        format = .current
        openURL = { _ in }
        signIn = .unavailable(Self.detail(of: error))
        toggledOn = []
    }

    /// Starts hearing how the mounts go, reads whether this Mac is signed in and, if it
    /// is, lists the Drives and mounts the ones toggled on. Then it resumes setting up where
    /// the last launch left it, and asks for the setup window if this Mac isn't set up.
    public func start() async {
        guard let client, signIn == .checking else { return }
        watchMounts(client)
        let attempt = nextAttempt()
        do {
            let account = try await client.account()
            guard attempt == attempts else { return }
            signIn = account.map(SignInState.signedIn) ?? .signedOut
        } catch {
            guard attempt == attempts else { return }
            signIn = .signedOut
            problem = .keychainUnreadable(Self.detail(of: error))
        }
        if case .signedIn = signIn {
            await listDrives()
        }
        await resumeOnboarding()
        if onboarding != nil {
            showOnboarding()
        }
    }

    /// Signs in: opens Clerk's sign-in page in the default browser, and waits for the user
    /// to finish there. ``cancelSignIn()`` stops the wait.
    public func startSignIn() async {
        guard let client else { return }
        let attempt = nextAttempt()
        signIn = .waitingForBrowser
        problem = nil
        do {
            let page = try await client.beginSignIn()
            guard attempt == attempts else {
                // Cancelled while it began, so the Client didn't have it to stop yet. A newer
                // sign-in that is waiting replaced it in the Client already.
                if signIn != .waitingForBrowser {
                    client.cancelSignIn()
                }
                return
            }
            guard let url = URL(string: page), url.scheme == "https" || url.scheme == "http"
            else {
                client.cancelSignIn()
                throw ClientError.Failed(detail: "the sign-in page is not a web address")
            }
            openURL(url)
            let account = try await client.finishSignIn()
            guard attempt == attempts else { return }
            signIn = .signedIn(account)
            await listDrives()
            await resumeOnboarding()
            if onboarding != nil {
                // The browser has the focus; the setup window takes it back.
                showOnboarding()
            }
        } catch {
            guard attempt == attempts else { return }
            signIn = .signedOut
            problem = Self.signInProblem(error)
        }
    }

    /// Stops a sign-in that is waiting for the browser.
    public func cancelSignIn() {
        guard let client, signIn == .waitingForBrowser else { return }
        nextAttempt()
        client.cancelSignIn()
        signIn = .signedOut
        problem = nil
    }

    /// Signs this Mac out, once every Drive is unmounted and has uploaded what it had
    /// left. The Master Key stays in the Keychain, and the toggles stay for the next
    /// sign-in.
    public func signOut() async {
        guard let client, case .signedIn = signIn, !isQuitting else { return }
        let attempt = nextAttempt()
        problem = nil
        isUnmountingAll = true
        await client.unmountAll()
        do {
            try await client.signOut()
            isUnmountingAll = false
            guard attempt == attempts else { return }
            signIn = .signedOut
            drives = .notListed
            phraseWords = []
            await resumeOnboarding()
        } catch {
            isUnmountingAll = false
            guard attempt == attempts else { return }
            problem = .signOutFailed(Self.detail(of: error))
            // Still signed in, so the Drives toggled on mount again.
            await listDrives()
        }
    }

    @discardableResult
    func nextAttempt() -> Int {
        attempts += 1
        return attempts
    }

    private static func signInProblem(_ error: any Error) -> Problem? {
        switch error as? ClientError {
        case .SignInCancelled: nil
        case .SignInTimedOut: .signInTimedOut
        case .SignInDeclined: .signInDeclined
        case .Failed(let detail): .signInFailed(detail)
        case .DriveNameInvalid, .DriveNameTaken, .NeedsRecoveryPhrase, .NothingToRecover,
            .RecoveryPhraseInvalid, .RecoveryPhraseOpensNoDrives, nil:
            .signInFailed(String(describing: error))
        }
    }

    static func detail(of error: any Error) -> String {
        if case .Failed(let detail) = error as? ClientError {
            return detail
        }
        return String(describing: error)
    }
}

// MARK: - The menu's words

extension MenuModel {
    /// The longest detail the menu shows. A longer one is cut, since a menu item never
    /// wraps.
    static let detailLength = 80

    /// The menu's items above Quit, in order.
    public var menu: [MenuEntry] {
        switch signIn {
        case .signedIn:
            problemEntries + uploadEntries + [.divider] + setupEntries + driveEntries
                + newDriveEntries + [.divider] + signInEntries
        default:
            problemEntries + signInEntries
        }
    }

    private var signInEntries: [MenuEntry] {
        switch signIn {
        case .checking:
            [.label(String(localized: "Checking sign-in…"))]
        case .unavailable(let detail):
            [.label(String(localized: "slashfs couldn't start")), .label(Self.cut(detail))]
        case .signedOut:
            [.button(String(localized: "Sign In…"), .signIn)]
        case .waitingForBrowser:
            [
                .label(String(localized: "Finish signing in in your browser…")),
                .label(String(localized: "Only invited accounts can sign in")),
                .button(String(localized: "Cancel"), .cancelSignIn),
            ]
        case .signedIn(let account):
            [
                .label(account.name ?? String(localized: "Signed in")),
                .button(String(localized: "Sign Out"), .signOut),
            ]
        }
    }

    /// "Continue Setup…", while this Mac isn't set up.
    private var setupEntries: [MenuEntry] {
        onboarding == nil ? [] : [.button(String(localized: "Continue Setup…"), .showOnboarding)]
    }

    /// "New Drive…", once this Mac is set up and the Drives are listed.
    private var newDriveEntries: [MenuEntry] {
        guard onboarding == nil, case .listed = drives else { return [] }
        return [.button(String(localized: "New Drive…"), .newDrive)]
    }

    /// The problem the menu shows, line by line, for the setup window's sign-in step.
    public var problemLines: [String] {
        problemEntries.compactMap {
            if case .label(let text) = $0 { text } else { nil }
        }
    }

    private var problemEntries: [MenuEntry] {
        switch problem {
        case nil:
            []
        case .signInTimedOut:
            [
                .label(String(localized: "Sign-in timed out")),
                .label(String(localized: "An account that isn't on the invite list can't finish")),
            ]
        case .signInDeclined:
            [.label(String(localized: "Sign-in was declined in the browser"))]
        case .signInFailed(let detail):
            [.label(String(localized: "Sign-in didn't complete")), .label(Self.cut(detail))]
        case .signOutFailed(let detail):
            [.label(String(localized: "Sign-out didn't complete")), .label(Self.cut(detail))]
        case .keychainUnreadable(let detail):
            [.label(String(localized: "slashfs couldn't read the Keychain")), .label(Self.cut(detail))]
        case .unmountFailed(let drive, let detail):
            [.label(String(localized: "Couldn't unmount \(drive)")), .label(Self.cut(detail))]
        case .mountsUnwatched(let detail):
            [.label(String(localized: "slashfs can't show upload status")), .label(Self.cut(detail))]
        }
    }

    static func cut(_ detail: String) -> String {
        guard detail.count > detailLength else { return detail }
        return String(detail.prefix(detailLength - 1)) + "…"
    }
}
