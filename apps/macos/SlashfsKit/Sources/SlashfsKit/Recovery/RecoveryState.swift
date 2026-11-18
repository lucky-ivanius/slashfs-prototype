/// How putting the Master Key back from the Recovery Phrase is going.
public enum RecoveryState: Sendable, Equatable {
    /// Nothing has been tried yet.
    case notStarted
    /// `slashfs recover` is checking the phrase.
    case recovering
    /// The Master Key is in this Mac's Keychain, and the user's Drives open here.
    case recovered
    /// The last try failed. The words typed are kept, so the user can fix one.
    case failed(RecoveryFailure)
}
