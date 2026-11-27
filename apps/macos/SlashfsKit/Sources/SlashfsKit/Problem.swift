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
    /// "Show Recovery Key" found no Master Key on this Mac to show.
    case recoveryKeyNotOnThisMac
    /// "Show Recovery Key" failed, as when the Mac couldn't ask for its password. It holds
    /// the detail.
    case showRecoveryKeyFailed(String)
    /// The Keychain couldn't be read. It holds the Client's detail.
    case keychainUnreadable(String)
    /// The Drive named `drive` didn't unmount, as when files are open on it. It holds the
    /// Client's detail.
    case unmountFailed(drive: String, String)
    /// The Client can't tell the app how its mounts are going. It holds the Client's
    /// detail.
    case mountsUnwatched(String)
    /// Clerk gave no link to accept the invitation to the Workspace named `workspace` at, so
    /// the user accepts it from Clerk's email.
    case invitationLinkMissing(workspace: String)
    /// Declining the invitation to the Workspace named `workspace` failed. It holds the
    /// Client's detail.
    case invitationFailed(workspace: String, String)
}
