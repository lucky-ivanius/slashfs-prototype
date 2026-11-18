/// Why a Drive couldn't be made, as onboarding and "New Drive…" tell the user.
public enum MakeDriveFailure: Sendable, Equatable {
    /// The name can't be a Drive's name. `reason` is the CLI's message, which says why.
    case invalidName(reason: String)
    /// The user already has a Drive called `name`.
    case nameTaken(name: String)
    /// This Mac isn't signed in, or its sign-in expired.
    case notSignedIn
    /// The user already has Drives, and this Mac has no Master Key that opens them. The
    /// Recovery Phrase puts it back.
    case noMasterKey
    /// Any other failure. Its description says what went wrong.
    case other(CLIError)

    /// The failure `error` reports, for a Drive asked to be called `name`.
    init(_ error: CLIError, name: String) {
        switch error {
        case .command(code: .invalidDriveName, let message, _): self = .invalidName(reason: message)
        case .command(code: .driveNameTaken, _, _): self = .nameTaken(name: name)
        case .command(code: .notSignedIn, _, _): self = .notSignedIn
        case .command(code: .noMasterKey, _, _): self = .noMasterKey
        default: self = .other(error)
        }
    }
}
