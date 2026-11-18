/// Why the Recovery Phrase didn't put the Master Key back, as recovery tells the user.
public enum RecoveryFailure: Sendable, Equatable {
    /// The word at `place`, counting from 1, isn't a Recovery Phrase word.
    case unknownWord(place: Int)
    /// Every word is a Recovery Phrase word, but they don't fit together: one is mistyped
    /// or in the wrong place.
    case invalidPhrase
    /// It is a Recovery Phrase, but not the one for this account's Drives.
    case wrongPhrase
    /// The account has no Drives yet, so there is nothing to recover. Setting up makes one.
    case nothingToRecover
    /// This Mac isn't signed in, or its sign-in expired.
    case notSignedIn
    /// Any other failure. Its description says what went wrong.
    case other(CLIError)

    init(_ error: CLIError) {
        switch error {
        case .command(code: .invalidRecoveryPhrase, _, let word?)
        where (1...RecoveryPhrase.wordCount).contains(word):
            self = .unknownWord(place: word)
        case .command(code: .invalidRecoveryPhrase, _, _): self = .invalidPhrase
        case .command(code: .wrongRecoveryPhrase, _, _): self = .wrongPhrase
        case .command(code: .nothingToRecover, _, _): self = .nothingToRecover
        case .command(code: .notSignedIn, _, _): self = .notSignedIn
        default: self = .other(error)
        }
    }
}
