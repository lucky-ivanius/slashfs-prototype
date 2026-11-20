import Foundation
import Observation

/// The state behind the menu bar menu, and the words the menu shows for it. It learns
/// everything through a ``SlashfsClient``.
@MainActor
@Observable
public final class MenuModel {
    /// Whether this Mac is signed in, and how a sign-in is going.
    public private(set) var signIn: SignInState
    /// What went wrong with the last thing the user asked for, if anything.
    public private(set) var problem: Problem?

    @ObservationIgnored private let client: (any SlashfsClient)?
    @ObservationIgnored private let openURL: @MainActor (URL) -> Void
    /// Counts reads and sign-ins, so a call that a newer one replaced, such as a cancelled
    /// sign-in still unwinding, leaves the state alone.
    @ObservationIgnored private var attempts = 0

    /// A model over `client`. `openURL` shows a web page in the default browser.
    public init(client: any SlashfsClient, openURL: @escaping @MainActor (URL) -> Void) {
        self.client = client
        self.openURL = openURL
        signIn = .checking
    }

    /// A model for an app whose Client couldn't be made. It offers nothing but Quit.
    public init(unavailable error: any Error) {
        client = nil
        openURL = { _ in }
        signIn = .unavailable(Self.detail(of: error))
    }

    /// Reads whether this Mac is signed in.
    public func start() async {
        guard let client, signIn == .checking else { return }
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

    /// Signs this Mac out. The Master Key stays in the Keychain.
    public func signOut() async {
        guard let client, case .signedIn = signIn else { return }
        let attempt = nextAttempt()
        problem = nil
        do {
            try await client.signOut()
            guard attempt == attempts else { return }
            signIn = .signedOut
        } catch {
            guard attempt == attempts else { return }
            problem = .signOutFailed(Self.detail(of: error))
        }
    }

    @discardableResult
    private func nextAttempt() -> Int {
        attempts += 1
        return attempts
    }

    private static func signInProblem(_ error: any Error) -> Problem? {
        switch error as? ClientError {
        case .SignInCancelled: nil
        case .SignInTimedOut: .signInTimedOut
        case .SignInDeclined: .signInDeclined
        case .Failed(let detail): .signInFailed(detail)
        case nil: .signInFailed(String(describing: error))
        }
    }

    private static func detail(of error: any Error) -> String {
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
        problemEntries + signInEntries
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
        }
    }

    private static func cut(_ detail: String) -> String {
        guard detail.count > detailLength else { return detail }
        return String(detail.prefix(detailLength - 1)) + "…"
    }
}
