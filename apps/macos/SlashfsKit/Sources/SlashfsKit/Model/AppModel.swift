import Foundation
import Observation

/// The App's state, which its views render. It learns everything through ``CLI``.
@MainActor
@Observable
public final class AppModel {
    /// The Drives mounted on this Mac, as last read.
    public private(set) var status: StatusState = .notRead
    /// The user's Drives on the App's network, as last listed.
    public private(set) var drives: DrivesState = .notRead
    /// Whether this Mac is signed in on the App's network, and how a sign-in is going.
    public private(set) var signIn: SignInState = .notRead
    /// The Recovery Phrase of the Master Key `slashfs init` has just made, which its sheet
    /// shows until the user has written it down. It is `nil` again once the sheet closes,
    /// and is never written anywhere.
    public internal(set) var recoveryPhrase: RecoveryPhrase?
    /// The Recovery Phrase the user is typing into recovery. It is emptied once the Master
    /// Key is back on this Mac, and kept after a failure so the user can fix one word.
    public var recoveryEntry = RecoveryPhraseEntry()
    /// How putting the Master Key back from ``recoveryEntry`` is going.
    public internal(set) var recovery: RecoveryState = .notStarted

    @ObservationIgnored let cli: CLI
    @ObservationIgnored private let desktop: Desktop
    /// Counts reads of ``signIn`` and sign-ins, so one that a newer one replaced, such as a
    /// cancelled sign-in still waiting for its process to exit, leaves the state alone.
    @ObservationIgnored private var signInAttempts = 0
    /// The menu and windows that are open now, by ID. The status is watched while any is.
    @ObservationIgnored private var shownSurfaces: Set<String> = []
    /// Tells the running ``keepStatusCurrent(refreshingEvery:)`` whether anything is shown,
    /// each time that changes.
    @ObservationIgnored private var visibilityChanges: AsyncStream<Bool>.Continuation?
    /// Counts calls of ``keepStatusCurrent(refreshingEvery:)``, so one that a newer call
    /// replaced leaves the newer one's ``visibilityChanges`` alone.
    @ObservationIgnored private var statusKeepers = 0

    /// How long a `status --watch` that stopped by itself is left before it starts again.
    static let watchRestartDelay = Duration.seconds(1)

    public init(cli: CLI, desktop: Desktop) {
        self.cli = cli
        self.desktop = desktop
    }

    /// Whether the menu offers "Sign In…": this Mac is known to be signed out, its last
    /// sign-in failed, or listing the Drives found it isn't signed in.
    public var offersSignIn: Bool {
        signIn.needsSignIn || drives == .failed(.notSignedIn)
    }

    /// Lists the user's Drives, with `slashfs drive list`. If the listing is cancelled, the
    /// Drives stay as they were.
    public func readDrives() async {
        do {
            let result = try await cli.result(of: ["drive", "list"], as: DrivesResult.self)
            drives = .read(result.drives)
        } catch let error as CLIError {
            drives = .failed(DrivesFailure(error))
        } catch {
            // Cancelled: nothing new is known.
        }
    }

    /// Reads which Drives are mounted, with `slashfs status`. If the read is cancelled, the
    /// status stays as it was.
    public func readStatus() async {
        do {
            let result = try await cli.result(of: ["status"], as: StatusResult.self)
            status = .read(result.drives)
        } catch let error as CLIError {
            status = .failed(error)
        } catch {
            // Cancelled: nothing new is known.
        }
    }

    /// Records that the menu or window `id` has opened. While any is open, the status is
    /// watched live.
    public func surfaceAppeared(_ id: String) {
        let wasShown = shownSurfaces.isEmpty == false
        shownSurfaces.insert(id)
        if wasShown == false {
            visibilityChanges?.yield(true)
        }
    }

    /// Records that the menu or window `id` has closed. Once none is open, the status is
    /// read every so often instead.
    public func surfaceDisappeared(_ id: String) {
        guard shownSurfaces.remove(id) != nil, shownSurfaces.isEmpty else { return }
        visibilityChanges?.yield(false)
    }

    /// Keeps ``status`` current until the calling task is cancelled. While the menu or a
    /// window is open, it runs `slashfs status --watch`, which reports each change at once.
    /// Otherwise it reads the status every `interval`. A later call replaces it, and it
    /// returns.
    public func keepStatusCurrent(refreshingEvery interval: Duration = .seconds(10)) async {
        let (changes, continuation) = AsyncStream.makeStream(
            of: Bool.self, bufferingPolicy: .bufferingNewest(1))
        statusKeepers += 1
        let keeper = statusKeepers
        visibilityChanges?.finish()
        visibilityChanges = continuation
        // Each change replaces the running watch or refresh, so a structured child task
        // can't hold it: the one running is stopped, and waited for, before the next.
        var running = startKeepingStatusCurrent(shown: shownSurfaces.isEmpty == false, interval)
        for await shown in changes {
            running.cancel()
            await running.value
            running = startKeepingStatusCurrent(shown: shown, interval)
        }
        running.cancel()
        await running.value
        if keeper == statusKeepers {
            continuation.finish()
            visibilityChanges = nil
        }
    }

    /// Starts watching the status if something is `shown`, or reading it every `interval`
    /// if not, until the returned task is cancelled.
    private func startKeepingStatusCurrent(shown: Bool, _ interval: Duration) -> Task<Void, Never> {
        Task {
            if shown {
                await watchStatus(restartingAfter: Self.watchRestartDelay)
            } else {
                await readStatus(every: interval)
            }
        }
    }

    /// Updates ``status`` with each report of `slashfs status --watch`, until the calling
    /// task is cancelled. If the watch stops by itself, it starts again after `delay`.
    private func watchStatus(restartingAfter delay: Duration) async {
        while Task.isCancelled == false {
            do {
                try await cli.watch(["status", "--watch"]) { event in
                    guard case .status(let drives) = event else { return }
                    await self.statusReported(drives)
                }
            } catch let error as CLIError {
                status = .failed(error)
            } catch {
                return  // Cancelled.
            }
            try? await Task.sleep(for: delay)
        }
    }

    private func statusReported(_ drives: [MountedDrive]) {
        status = .read(drives)
    }

    /// Reads ``status`` now and then every `interval`, until the calling task is cancelled.
    private func readStatus(every interval: Duration) async {
        while Task.isCancelled == false {
            await readStatus()
            try? await Task.sleep(for: interval)
        }
    }

    /// Asks the user to let slashfs post notifications, so the CLI's first one, such as
    /// changes lost at a logout, isn't dropped. macOS asks only once, and remembers the
    /// answer.
    public func askToAllowNotifications() async {
        await desktop.askToAllowNotifications()
    }

    /// Reads whether this Mac is signed in, with `slashfs session`. If the read is
    /// cancelled, ``signIn`` stays as it was.
    public func readSignIn() async {
        let attempt = startSignInAttempt()
        do {
            let result = try await cli.result(of: ["session"], as: SessionResult.self)
            update(attempt, to: result.isSignedIn ? .signedIn : .signedOut)
        } catch let error as CLIError {
            update(attempt, to: .failed(SignInFailure(error)))
        } catch {
            // Cancelled: nothing new is known.
        }
    }

    /// Signs in with `slashfs login`: opens the sign-in page the CLI sends in the default
    /// browser, waits for the user to finish there, then brings the App to the front.
    ///
    /// Cancelling the calling task stops the CLI, which stops listening for the browser,
    /// and leaves this Mac signed out.
    public func signInWithBrowser() async {
        let attempt = startSignInAttempt()
        signIn = .openingBrowser
        do {
            _ = try await cli.result(of: ["login"], as: LoginResult.self) { event in
                guard case .openURL(let url) = event else { return }
                await self.browserOpened(url, attempt: attempt)
            }
            if update(attempt, to: .signedIn) {
                desktop.bringAppToFront()
            }
        } catch let error as CLIError {
            update(attempt, to: .failed(SignInFailure(error)))
        } catch {
            // Cancelled: the CLI has stopped, so nothing is waiting for the browser.
            update(attempt, to: .signedOut)
        }
    }

    private func browserOpened(_ url: URL, attempt: Int) {
        guard attempt == signInAttempts else { return }
        desktop.openInBrowser(url)
        signIn = .waitingForBrowser
    }

    private func startSignInAttempt() -> Int {
        signInAttempts += 1
        return signInAttempts
    }

    /// Sets ``signIn`` to `state`, unless a newer attempt than `attempt` has started.
    /// Returns whether it did.
    @discardableResult
    private func update(_ attempt: Int, to state: SignInState) -> Bool {
        guard attempt == signInAttempts else { return false }
        signIn = state
        return true
    }
}
