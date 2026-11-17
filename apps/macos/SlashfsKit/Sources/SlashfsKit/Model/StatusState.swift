/// What the App knows about the Drives mounted on this Mac.
public enum StatusState: Sendable, Equatable {
    /// The status hasn't been read yet.
    case notRead
    /// The latest read listed these Drives. None are mounted if it is empty.
    case read([MountedDrive])
    /// The latest read failed.
    case failed(CLIError)
}
