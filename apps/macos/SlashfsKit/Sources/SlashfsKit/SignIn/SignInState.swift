/// Whether this Mac is signed in on the App's network, and how a sign-in is going.
public enum SignInState: Sendable, Equatable {
    /// It hasn't been read yet.
    case notRead
    /// This Mac isn't signed in. Onboarding offers "Sign in".
    case signedOut
    /// A sign-in has started, and the CLI hasn't sent its sign-in page yet.
    case openingBrowser
    /// The sign-in page is open in the browser, and the CLI is waiting for the user to
    /// finish there.
    case waitingForBrowser
    /// This Mac is signed in.
    case signedIn
    /// The last sign-in, or the read of whether this Mac is signed in, failed.
    case failed(SignInFailure)

    /// Whether this Mac is known to be signed out, or its last sign-in failed, so the App
    /// offers to sign in.
    public var needsSignIn: Bool {
        switch self {
        case .signedOut, .failed: true
        case .notRead, .openingBrowser, .waitingForBrowser, .signedIn: false
        }
    }
}
