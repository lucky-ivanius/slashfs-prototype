/// What a mounted Drive is doing, as the menu says it in plain words.
public enum DriveCondition: Sendable, Equatable {
    /// Commits have stopped, because another writer moved the Drive's Head or took its
    /// Writer Lease. What is Pending here can't be Committed. `reason` says which.
    case blocked(reason: String)
    /// The Drive is read-only here, because another Mac is writing to it.
    case readOnly
    /// A Commit is running.
    case committing
    /// The latest Commit failed, and it will be tried again. `error` says why it failed.
    case retrying(error: String)
    /// Mounted, with nothing out of the ordinary.
    case mounted
}

extension DriveStatus {
    /// What the Drive is doing. When more than one is true, the one the user most needs to
    /// know comes first: blocked, read-only, committing, then retrying.
    public var condition: DriveCondition {
        if isBlocked {
            return .blocked(reason: lastError ?? "another Commit moved the Drive's Head")
        }
        if isReadOnly { return .readOnly }
        if isCommitting { return .committing }
        if let lastError { return .retrying(error: lastError) }
        return .mounted
    }
}
