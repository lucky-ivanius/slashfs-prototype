/// Why a sign-in failed, as onboarding tells the user.
public enum SignInFailure: Sendable, Equatable {
    /// Nobody finished signing in in the browser within 5 minutes. Clerk turns away an
    /// account that isn't invited on its own page, so this is also how that ends.
    case timedOut
    /// Any other failure. Its description says what went wrong.
    case other(CLIError)

    init(_ error: CLIError) {
        switch error {
        case .command(code: .signInTimedOut, _, _): self = .timedOut
        default: self = .other(error)
        }
    }
}
