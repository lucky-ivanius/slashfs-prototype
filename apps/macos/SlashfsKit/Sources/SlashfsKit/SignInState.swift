/// Whether this Mac is signed in, and how a sign-in is going.
public enum SignInState: Equatable, Sendable {
    /// The Keychain hasn't been read yet.
    case checking
    /// The app has no working Client, so it can't sign in. It holds why, for diagnosis.
    case unavailable(String)
    /// Nobody is signed in.
    case signedOut
    /// The sign-in page is open in the browser, and the Client waits for the user to
    /// finish there.
    case waitingForBrowser
    /// `Account` is signed in.
    case signedIn(Account)
}
