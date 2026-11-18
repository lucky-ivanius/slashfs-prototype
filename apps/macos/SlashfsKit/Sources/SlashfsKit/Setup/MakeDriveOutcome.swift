/// How asking for a new Drive went.
public enum MakeDriveOutcome: Sendable, Equatable {
    /// The Drive called `name` is made. If this also made the Master Key, its Recovery
    /// Phrase is in ``AppModel/recoveryPhrase`` until the user has written it down.
    case made(name: String)
    /// No Drive was made.
    case failed(MakeDriveFailure)
}
