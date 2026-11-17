/// What the App knows about the user's Drives.
public enum DrivesState: Sendable, Equatable {
    /// They haven't been listed yet.
    case notRead
    /// The latest listing found these Drives. The user has none if it is empty.
    case read([Drive])
    /// The latest listing failed.
    case failed(DrivesFailure)
}
