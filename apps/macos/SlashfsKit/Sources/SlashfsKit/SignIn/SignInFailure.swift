/// Why a sign-in failed, as onboarding tells the user.
public enum SignInFailure: Sendable, Equatable {
    /// Nobody finished signing in in the browser within 5 minutes.
    case timedOut
    /// The account isn't on the invite list.
    case notInvited
    /// Any other failure. Its description says what went wrong.
    case other(CLIError)

    init(_ error: CLIError) {
        switch error {
        case .command(code: .signInTimedOut, _): self = .timedOut
        case .command(code: .notInvited, _): self = .notInvited
        default: self = .other(error)
        }
    }
}
