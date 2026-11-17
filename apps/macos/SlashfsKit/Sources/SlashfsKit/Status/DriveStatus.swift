/// What a mounted Drive's server says about it.
public struct DriveStatus: Sendable, Equatable, Decodable {
    /// The Drive's name.
    public let name: String
    /// Whether the Drive is read-only here, because another Mac holds its Writer Lease.
    public let isReadOnly: Bool
    /// The Pending bytes of file content.
    public let pendingBytes: UInt64
    /// Whether anything at all is Pending, even with no file content.
    public let isPending: Bool
    /// Whether a Commit is running.
    public let isCommitting: Bool
    /// Whether Commits have stopped, because another writer moved the Head or took the
    /// Writer Lease. ``lastError`` says which.
    public let isBlocked: Bool
    /// The latest Commit that landed since the Drive was mounted.
    public let lastCommit: LastCommit?
    /// Why the latest Commit failed, if it did.
    public let lastError: String?

    public init(
        name: String, isReadOnly: Bool, pendingBytes: UInt64, isPending: Bool,
        isCommitting: Bool, isBlocked: Bool, lastCommit: LastCommit?, lastError: String?
    ) {
        self.name = name
        self.isReadOnly = isReadOnly
        self.pendingBytes = pendingBytes
        self.isPending = isPending
        self.isCommitting = isCommitting
        self.isBlocked = isBlocked
        self.lastCommit = lastCommit
        self.lastError = lastError
    }

    private enum CodingKeys: String, CodingKey {
        case name = "drive"
        case isReadOnly = "read_only"
        case pendingBytes = "pending_bytes"
        case isPending = "pending"
        case isCommitting = "committing"
        case isBlocked = "blocked"
        case lastCommit = "last_commit"
        case lastError = "last_error"
    }
}
