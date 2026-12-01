import Foundation
import Observation

/// The state behind the menu bar menu and the words it shows, learned through a ``SlashfsClient``
@MainActor
@Observable
public final class MenuModel {
    public internal(set) var signIn: SignInState
    public internal(set) var problem: Problem?
    public internal(set) var drives: DrivesState = .notListed
    public internal(set) var mounts: [String: MountReport] = [:]
    public internal(set) var mountFailures: [String: String] = [:]
    public internal(set) var isQuitting = false
    public internal(set) var uploadWait: UploadWait?
    public internal(set) var uploadWaitWindowRequests = 0
    public internal(set) var toggledOn: Set<String>
    public internal(set) var onboarding: OnboardingStep?
    public internal(set) var onboardingProblem: SetupProblem?
    public internal(set) var onboardingIsBusy = false
    public internal(set) var pickedDrives: Set<String> = []
    public internal(set) var onboardingWindowRequests = 0
    public internal(set) var newDriveProblem: SetupProblem?
    public internal(set) var isCreatingDrive = false
    public internal(set) var recoveryKey: RecoveryKey?
    public internal(set) var copiedRecoveryKey: RecoveryKeyForm?
    public internal(set) var recoveryKeyWindowRequests = 0
    public internal(set) var isShowingRecoveryKey = false
    public internal(set) var remindsOfRecoveryKey = false
    public internal(set) var agents: AgentsState = .notListed
    public internal(set) var newAgent: CreatedAgent?
    public internal(set) var copiedAgentToken = false
    public internal(set) var isCreatingAgent = false
    public internal(set) var removingAgents: Set<String> = []
    public internal(set) var agentProblem: AgentProblem?
    public internal(set) var launchAtLogin: LaunchAtLoginState = .off
    public internal(set) var launchAtLoginProblem: String?
    public internal(set) var workspaceProblem: WorkspaceProblem?
    public internal(set) var isCreatingWorkspace = false
    public internal(set) var memberProblem: WorkspaceProblem?
    public internal(set) var isInvitingMember = false
    public internal(set) var invitedMember: String?
    public internal(set) var answeringInvitations: Set<String> = []

    @ObservationIgnored let client: (any SlashfsClient)?
    @ObservationIgnored let toggles: (any MountToggles)?
    @ObservationIgnored let keptProgress: (any OnboardingProgressStore)?
    @ObservationIgnored let format: MenuFormat
    @ObservationIgnored let openURL: @MainActor (URL) -> Void
    @ObservationIgnored let notify: @MainActor (Notice) -> Void
    @ObservationIgnored let launchSetup: LaunchAtLoginSetup?
    @ObservationIgnored let ownerCheck: (any OwnerCheck)?
    @ObservationIgnored let copy: @MainActor (String) -> Void
    @ObservationIgnored var quitTask: Task<Void, Never>?
    @ObservationIgnored var quitReason = LeaveReason.quit
    @ObservationIgnored var toldLostChanges: Set<String> = []
    /// Counts reads and sign-ins, so a call that a newer one replaced leaves the state alone
    @ObservationIgnored private var attempts = 0
    var isUnmountingAll = false
    @ObservationIgnored var unmountedHere: Set<String> = []
    @ObservationIgnored var endWait: CheckedContinuation<Void, Never>?
    @ObservationIgnored var waits = 0
    var leaving: Task<Void, Never>?
    @ObservationIgnored var askedReminderSinceMount = false
    @ObservationIgnored var updates: Task<Void, Never>?
    @ObservationIgnored var opensWhenMounted: Set<String> = []
    @ObservationIgnored let refreshInterval: Duration
    @ObservationIgnored var refreshing: Task<Void, Never>?
    @ObservationIgnored let acceptCheckInterval: Duration
    @ObservationIgnored var followingAccept: Task<Void, Never>?

    public init(
        client: any SlashfsClient, toggles: any MountToggles,
        progress: any OnboardingProgressStore, format: MenuFormat = .current,
        launchAtLogin: LaunchAtLoginSetup? = nil,
        notify: @escaping @MainActor (Notice) -> Void = { _ in },
        ownerCheck: (any OwnerCheck)? = nil,
        copy: @escaping @MainActor (String) -> Void = { _ in },
        refreshEvery: Duration = .seconds(5 * 60),
        acceptCheckEvery: Duration = .seconds(10),
        openURL: @escaping @MainActor (URL) -> Void
    ) {
        refreshInterval = refreshEvery
        acceptCheckInterval = acceptCheckEvery
        self.client = client
        self.toggles = toggles
        keptProgress = progress
        self.format = format
        launchSetup = launchAtLogin
        self.notify = notify
        self.ownerCheck = ownerCheck
        self.copy = copy
        self.openURL = openURL
        signIn = .checking
        toggledOn = toggles.driveIDs
    }

    public init(unavailable error: any Error) {
        client = nil
        toggles = nil
        keptProgress = nil
        format = .current
        launchSetup = nil
        notify = { _ in }
        ownerCheck = nil
        copy = { _ in }
        openURL = { _ in }
        refreshInterval = .seconds(5 * 60)
        acceptCheckInterval = .seconds(10)
        signIn = .unavailable(Self.detail(of: error))
        toggledOn = []
    }

    /// Clears dead mounts, reads the sign-in, lists and mounts the Drives toggled on, and resumes
    /// setup. Then lists the Drives again every few minutes while signed in
    public func start() async {
        guard let client, signIn == .checking else { return }
        refreshLaunchAtLogin()
        startRefreshing()
        try? await client.clearDeadMounts()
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

    public func startSignIn() async {
        guard let client else { return }
        let attempt = nextAttempt()
        signIn = .waitingForBrowser
        problem = nil
        do {
            let page = try await client.beginSignIn()
            guard attempt == attempts else {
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
            await resumeOnboarding(afterSignIn: true)
            if onboarding != nil {
                showOnboarding()
            }
        } catch {
            guard attempt == attempts else { return }
            signIn = .signedOut
            problem = Self.signInProblem(error)
        }
    }

    public func cancelSignIn() {
        guard let client, signIn == .waitingForBrowser else { return }
        nextAttempt()
        client.cancelSignIn()
        signIn = .signedOut
        problem = nil
    }

    /// Signs out once every Drive has unmounted and uploaded, or the user signs out anyway. The
    /// Master Key stays in the Keychain, since deleting it would delete it on every Mac
    public func signOut() async {
        guard let client, case .signedIn = signIn, !isQuitting, leaving == nil else { return }
        await leave(.signOut, failing: Problem.signOutFailed) {
            try await client.signOut()
        }
    }

    public var thisMacLine: String {
        guard case .signedIn(let account) = signIn else { return String(localized: "Not signed in") }
        return account.name.map { String(localized: "Signed in as \($0)") } ?? String(localized: "Signed in")
    }

    public static func version(_ short: String, build: String) -> String {
        String(localized: "Version \(short) (\(build))")
    }

    /// Returns once every Drive has unmounted and uploaded, or the user quits anyway. A second
    /// call waits for the same Quit
    public func quit() async {
        await quitting().value
    }

    private func leave(
        _ reason: LeaveReason, failing problem: @escaping (String) -> Problem,
        finish: @escaping @MainActor () async throws -> Void
    ) async {
        let task = Task {
            let attempt = self.nextAttempt()
            self.problem = nil
            await self.waitForUploads(reason)
            do {
                try await finish()
                self.isUnmountingAll = self.isQuitting
                guard attempt == self.attempts else { return }
                await self.signedOut()
            } catch {
                self.isUnmountingAll = self.isQuitting
                guard attempt == self.attempts else { return }
                self.problem = problem(Self.detail(of: error))
                if case .signedIn = self.signIn, !self.isQuitting {
                    await self.listDrives()
                }
            }
        }
        leaving = task
        await task.value
        leaving = nil
    }

    private func signedOut() async {
        signIn = .signedOut
        drives = .notListed
        remindsOfRecoveryKey = false
        askedReminderSinceMount = false
        hideRecoveryKey()
        forgetAgents()
        forgetWorkspaces()
        await resumeOnboarding()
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
        case .DriveNameInvalid, .DriveNameTaken, .NeedsRecoveryKey, .NothingToRecover,
            .RecoveryKeyInvalid, .WrongRecoveryKey, .AgentNameInvalid, .AgentNeedsDrives,
            .AgentDrivesInSeveralWorkspaces, .WorkspaceNameInvalid, .WorkspacesOff, .NotAdmin,
            nil:
            .signInFailed(String(describing: error))
        }
    }

    nonisolated static func detail(of error: any Error) -> String {
        if case .Failed(let detail) = error as? ClientError {
            return detail
        }
        return String(describing: error)
    }
}

extension MenuModel {
    static let detailLength = 80

    public var menu: [MenuEntry] {
        switch signIn {
        case .signedIn:
            problemEntries + uploadEntries + waitEntries + recoveryKeyReminderEntries + [.divider]
                + setupEntries + invitationEntries + driveEntries
                + newDriveEntries + agentsEntries + workspaceEntries + [.divider] + signInEntries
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

    private var setupEntries: [MenuEntry] {
        onboarding == nil ? [] : [.button(String(localized: "Continue Setup…"), .showOnboarding)]
    }

    private var newDriveEntries: [MenuEntry] {
        guard onboarding == nil, case .listed = drives else { return [] }
        return [.button(String(localized: "New Drive…"), .newDrive)]
    }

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
        case .recoveryKeyNotOnThisMac:
            [
                .label(String(localized: "This Mac doesn't have your Master Key")),
                .label(String(localized: "Enter your Recovery Key in Setup to open your Drives here")),
            ]
        case .showRecoveryKeyFailed(let detail):
            [.label(String(localized: "Couldn't show your Recovery Key")), .label(Self.cut(detail))]
        case .keychainUnreadable(let detail):
            [.label(String(localized: "slashfs couldn't read the Keychain")), .label(Self.cut(detail))]
        case .unmountFailed(let drive, let detail):
            [.label(String(localized: "Couldn't unmount \(drive)")), .label(Self.cut(detail))]
        case .mountsUnwatched(let detail):
            [.label(String(localized: "slashfs can't show upload status")), .label(Self.cut(detail))]
        case .invitationLinkMissing(let workspace):
            [
                .label(String(localized: "Accept the invitation to \(workspace) from its email")),
                .label(String(localized: "Look for an email inviting you to \(workspace)")),
            ]
        case .invitationFailed(let workspace, let detail):
            [.label(String(localized: "Couldn't decline the invitation to \(workspace)")), .label(Self.cut(detail))]
        }
    }

    static func cut(_ detail: String) -> String {
        guard detail.count > detailLength else { return detail }
        return String(detail.prefix(detailLength - 1)) + "…"
    }
}
