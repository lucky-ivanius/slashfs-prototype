/// What went wrong with the last thing the user asked for. The menu shows it until they
/// ask for something else.
public enum Problem: Equatable, Sendable {
    /// Nobody finished signing in in the browser within five minutes. Clerk keeps an
    /// account that isn't invited on its sign-in page, so this is how its sign-in ends.
    case signInTimedOut
    /// The browser came back with an error, such as the user declining access.
    case signInDeclined
    /// Sign-in failed some other way. It holds the Client's detail.
    case signInFailed(String)
    /// Sign-out failed. It holds the Client's detail.
    case signOutFailed(String)
    /// Removing this Mac failed, so it is still signed in if it was, and keeps its Master
    /// Key. It holds the Client's detail.
    case removeThisMacFailed(String)
    /// The Keychain couldn't be read. It holds the Client's detail.
    case keychainUnreadable(String)
    /// The Drive named `drive` didn't unmount, as when files are open on it. It holds the
    /// Client's detail.
    case unmountFailed(drive: String, String)
    /// The Client can't tell the app how its mounts are going. It holds the Client's
    /// detail.
    case mountsUnwatched(String)
}
