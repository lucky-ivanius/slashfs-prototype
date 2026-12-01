public enum Problem: Equatable, Sendable {
    case signInTimedOut
    case signInDeclined
    case signInFailed(String)
    case signOutFailed(String)
    case recoveryKeyNotOnThisMac
    case showRecoveryKeyFailed(String)
    case keychainUnreadable(String)
    case unmountFailed(drive: String, String)
    case mountsUnwatched(String)
    case invitationLinkMissing(workspace: String)
    case invitationFailed(workspace: String, String)
}
