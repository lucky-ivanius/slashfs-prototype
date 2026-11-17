import Foundation
import Observation

/// The App's state, which its views render. It learns everything through ``CLI``.
@MainActor
@Observable
public final class AppModel {
    /// The Drives mounted on this Mac, as last read.
    public private(set) var status: StatusState = .notRead
    /// Whether this Mac is signed in on the App's network, and how a sign-in is going.
    public private(set) var signIn: SignInState = .notRead

    @ObservationIgnored private let cli: CLI
    @ObservationIgnored private let desktop: Desktop
    /// Counts reads of ``signIn`` and sign-ins, so one that a newer one replaced, such as a
    /// cancelled sign-in still waiting for its process to exit, leaves the state alone.
    @ObservationIgnored private var signInAttempts = 0

    public init(cli: CLI, desktop: Desktop) {
        self.cli = cli
        self.desktop = desktop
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
