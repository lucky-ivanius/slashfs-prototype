/// One of the user's Drives on the App's network, as `slashfs drive list` lists it.
public struct Drive: Sendable, Equatable, Identifiable, Decodable {
    /// The Drive ID, in hex.
    public let id: String
    /// The Drive's name.
    public let name: String
    /// Where the Drive was mounted on this Mac when it was listed, or `nil` if it wasn't.
    /// The App shows it, and never looks inside (ADR-0013).
    public let mountpoint: String?
    /// Whether "Mount at login" is on: a launchd job mounts the Drive at every login.
    public let mountsAtLogin: Bool

    public init(id: String, name: String, mountpoint: String?, mountsAtLogin: Bool) {
        self.id = id
        self.name = name
        self.mountpoint = mountpoint
        self.mountsAtLogin = mountsAtLogin
    }

    private enum CodingKeys: String, CodingKey {
        case id
        case name
        case mountpoint
        case mountsAtLogin = "mount_at_login"
    }
}
