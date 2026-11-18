/// Why the user's Drives couldn't be listed, as the menu tells the user.
public enum DrivesFailure: Sendable, Equatable {
    /// This Mac isn't signed in, or its sign-in expired.
    case notSignedIn
    /// The user has Drives, but this Mac has no Master Key that opens them. The Recovery
    /// Phrase puts it back.
    case noMasterKey
    /// Any other failure. Its description says what went wrong.
    case other(CLIError)

    init(_ error: CLIError) {
        switch error {
        case .command(code: .notSignedIn, _, _): self = .notSignedIn
        case .command(code: .noMasterKey, _, _): self = .noMasterKey
        default: self = .other(error)
        }
    }
}
