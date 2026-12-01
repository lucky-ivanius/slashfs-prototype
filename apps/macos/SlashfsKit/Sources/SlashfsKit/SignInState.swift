public enum SignInState: Equatable, Sendable {
    case checking
    case unavailable(String)
    case signedOut
    case waitingForBrowser
    case signedIn(Account)
}
