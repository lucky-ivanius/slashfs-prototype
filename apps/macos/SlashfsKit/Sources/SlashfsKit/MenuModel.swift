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
    /// Whether the app is quitting, once every Drive has uploaded what it had left.
    public internal(set) var isQuitting = false
    /// The wait while every Drive uploads what it had left, before the app quits or signs
    /// out. The wait window shows it.
    public internal(set) var uploadWait: UploadWait?
    /// Goes up each time the app should show the wait window: when a wait begins with
    /// something left to upload, and from the menu while it waits.
    public internal(set) var uploadWaitWindowRequests = 0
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
    /// The Recovery Key its window shows, from "Show Recovery Key" until the window closes.
    public internal(set) var recoveryKey: RecoveryKey?
    /// Which form of the Recovery Key the user last copied while it shows.
    public internal(set) var copiedRecoveryKey: RecoveryKeyForm?
    /// Goes up each time the app should show the Recovery Key window.
    public internal(set) var recoveryKeyWindowRequests = 0
    /// Whether "Show Recovery Key" is waiting for the owner check or the Client.
    public internal(set) var isShowingRecoveryKey = false
    /// Whether the menu reminds the user to copy their Recovery Key: only this Mac has
    /// opened the account's Drives, and they haven't copied it.
    public internal(set) var remindsOfRecoveryKey = false
    /// The Agents, as the Agents window shows them.
    public internal(set) var agents: AgentsState = .notListed
    /// The Agent "New Agent…" just made, with its token, which shows only until the Admin is
    /// done with it.
    public internal(set) var newAgent: CreatedAgent?
    /// Whether the new Agent's token was copied while it shows.
    public internal(set) var copiedAgentToken = false
    /// Whether "New Agent…" is making an Agent.
    public internal(set) var isCreatingAgent = false
    /// The Agents being removed, by Agent ID.
    public internal(set) var removingAgents: Set<String> = []
    /// Why the last "New Agent…" or "Remove" failed, if it did.
    public internal(set) var agentProblem: AgentProblem?
    /// Whether the app opens at login, as Settings shows it.
    public internal(set) var launchAtLogin: LaunchAtLoginState = .off
    /// Why the last change to Launch at login failed, if it did. It holds the detail.
    public internal(set) var launchAtLoginProblem: String?
    /// Why the last "New Workspace…" failed, if it did.
    public internal(set) var workspaceProblem: WorkspaceProblem?
    /// Whether "New Workspace…" is making a Workspace.
    public internal(set) var isCreatingWorkspace = false
    /// Why the last "Invite Member…" failed, if it did.
    public internal(set) var memberProblem: WorkspaceProblem?
    /// Whether "Invite Member…" is sending an invitation.
    public internal(set) var isInvitingMember = false
    /// The email address "Invite Member…" last invited, until the window asks for another.
    public internal(set) var invitedMember: String?
    /// The invitations being declined, by Workspace ID.
    public internal(set) var answeringInvitations: Set<String> = []

    @ObservationIgnored let client: (any SlashfsClient)?
    @ObservationIgnored let toggles: (any MountToggles)?
    @ObservationIgnored let keptProgress: (any OnboardingProgressStore)?
    @ObservationIgnored let format: MenuFormat
    @ObservationIgnored let openURL: @MainActor (URL) -> Void
    /// Posts a notification.
    @ObservationIgnored let notify: @MainActor (Notice) -> Void
    /// The login job and the user's setting for it, if the app has one.
    @ObservationIgnored let launchSetup: LaunchAtLoginSetup?
    /// Asks for the Mac's login password or Touch ID before the Recovery Key shows. With
    /// none, it never shows.
    @ObservationIgnored let ownerCheck: (any OwnerCheck)?
    /// Puts text on the pasteboard, as Copy does.
    @ObservationIgnored let copy: @MainActor (String) -> Void
    /// The Quit that is running, which logout and a second Quit wait for too.
    @ObservationIgnored var quitTask: Task<Void, Never>?
    /// What the running Quit leads to: the app quitting, or the Mac logging out, restarting
    /// or shutting down once it has.
    @ObservationIgnored var quitReason = LeaveReason.quit
    /// The Drives whose lost changes this run has asked the Client about, by Drive ID.
    @ObservationIgnored var toldLostChanges: Set<String> = []
    /// Counts reads and sign-ins, so a call that a newer one replaced, such as a cancelled
    /// sign-in still unwinding, leaves the state alone.
    @ObservationIgnored private var attempts = 0
    /// Whether every Drive is being unmounted, for Quit or Sign Out. The mounts ending then
    /// is not the user unmounting them, and no Drive may mount meanwhile.
    var isUnmountingAll = false
    /// The Drives the app unmounted to quit or sign out, by Drive ID, until
    /// their reports say so. Their mounts ending is not the user ejecting them, even when
    /// the report comes after the wait.
    @ObservationIgnored var unmountedHere: Set<String> = []
    /// Ends the running wait for uploads, from the Client or after "… Anyway".
    @ObservationIgnored var endWait: CheckedContinuation<Void, Never>?
    /// Counts waits, so a late "… Anyway" timer leaves a newer wait alone.
    @ObservationIgnored var waits = 0
    /// Signing out, from its wait until it is done. Quit waits for it.
    var leaving: Task<Void, Never>?
    /// Whether this sign-in has asked about the reminder since a Drive mounted.
    @ObservationIgnored var askedReminderSinceMount = false
    /// Hears the Client's mount reports, in order, for as long as the app runs.
    @ObservationIgnored var updates: Task<Void, Never>?
    /// The Drives to open in Finder once they are mounted, by Drive ID.
    @ObservationIgnored var opensWhenMounted: Set<String> = []
    /// How often the Drives are listed again while signed in, so new invitations show and an
    /// Admin's app seals the Workspace Key to Members who joined (ADR-0022).
    @ObservationIgnored let refreshInterval: Duration
    /// Lists the Drives again every `refreshInterval`, for as long as the app runs.
    @ObservationIgnored var refreshing: Task<Void, Never>?
    /// How often the Drives are listed again after the user opens an invitation's link, until
    /// Clerk says they joined.
    @ObservationIgnored let acceptCheckInterval: Duration
    /// Lists the Drives again while the user accepts an invitation in the browser.
    @ObservationIgnored var followingAccept: Task<Void, Never>?

    /// A model over `client`, which keeps the Drives' toggles in `toggles`, how far setting
    /// up went in `progress`, and words times and sizes with `format`. `launchAtLogin` is
    /// the login job, if the app has one. `notify` posts a notification. `ownerCheck` asks for
    /// the Mac's login password or Touch ID before the Recovery Key shows, and `copy` puts it
    /// on the pasteboard. The Drives are listed again every `refreshEvery` while signed in, and
    /// every `acceptCheckEvery` while the user accepts an invitation in the browser.
    /// `openURL` shows a web page in the default browser, or a folder in Finder.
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

    /// A model for an app whose Client couldn't be made. It offers nothing but Quit.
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

    /// Clears what a crash left mounted, starts hearing how the mounts go, reads whether
    /// this Mac is signed in and, if it is, lists the Drives, tells what the last run lost
    /// and mounts the ones toggled on. Then it resumes setting up where the last launch
    /// left it, and asks for the setup window if this Mac isn't set up. From then on, it
    /// lists the Drives again every few minutes while signed in.
    public func start() async {
        guard let client, signIn == .checking else { return }
        refreshLaunchAtLogin()
        startRefreshing()
        // Calls on a mount a crash left on a dead server hang, Finder's included, so they go
        // first. Each mount clears its own as well, so a failure here costs nothing more.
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
            await resumeOnboarding(afterSignIn: true)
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

    /// Signs this Mac out, once every Drive is unmounted and has uploaded what it had left
    /// or the user signs out anyway. The session goes, and the Master Key stays in the
    /// Keychain, so signing back in needs no Recovery Key. Nothing deletes the Master Key:
    /// iCloud Keychain syncs it, and deleting it here would delete it on every Mac. The
    /// toggles stay for the next sign-in.
    public func signOut() async {
        guard let client, case .signedIn = signIn, !isQuitting, leaving == nil else { return }
        await leave(.signOut, failing: Problem.signOutFailed) {
            try await client.signOut()
        }
    }

    /// Who this Mac is signed in as, for Settings.
    public var thisMacLine: String {
        guard case .signedIn(let account) = signIn else { return String(localized: "Not signed in") }
        return account.name.map { String(localized: "Signed in as \($0)") } ?? String(localized: "Signed in")
    }

    /// This build's version as About shows it, such as "Version 0.1.0 (1)".
    public static func version(_ short: String, build: String) -> String {
        String(localized: "Version \(short) (\(build))")
    }

    /// Quits once every Drive is unmounted and has uploaded what it had left, or the user
    /// quits anyway. Signing out finishes first, if it is waiting already. The toggles stay,
    /// so the same Drives mount at the next launch. A second call waits for the same Quit.
    public func quit() async {
        await quitting().value
    }

    /// Signs out, as the one thing leaving, which Quit waits for: waits
    /// for the uploads, then runs `finish`. If `finish` fails, the problem says why and a
    /// Mac still signed in mounts its Drives again, unless the app quits meanwhile.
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
                // A Quit asked for meanwhile keeps every Drive unmounted.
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

    /// The state once nobody is signed in on this Mac.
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

// MARK: - The menu's words

extension MenuModel {
    /// The longest detail the menu shows. A longer one is cut, since a menu item never
    /// wraps.
    static let detailLength = 80

    /// The menu's items above Quit, in order.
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
