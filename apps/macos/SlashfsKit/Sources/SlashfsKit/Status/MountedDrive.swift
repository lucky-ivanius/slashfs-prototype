/// A Drive mounted on this Mac, as `slashfs status` reports it.
public struct MountedDrive: Sendable, Equatable, Identifiable, Decodable {
    /// Where the Drive is mounted. The App shows it, and never looks inside (ADR-0013).
    public let mountpoint: String
    /// What the Drive's server says about it, or `nil` if the server isn't answering.
    public let status: DriveStatus?

    public var id: String { mountpoint }

    public init(mountpoint: String, status: DriveStatus?) {
        self.mountpoint = mountpoint
        self.status = status
    }

    private enum CodingKeys: String, CodingKey {
        case mountpoint
        case answering
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        mountpoint = try container.decode(String.self, forKey: .mountpoint)
        // An answering Drive's status is in the same object, beside its mountpoint.
        let answering = try container.decode(Bool.self, forKey: .answering)
        status = answering ? try DriveStatus(from: decoder) : nil
    }
}
