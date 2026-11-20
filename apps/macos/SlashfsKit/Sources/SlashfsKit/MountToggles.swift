import Foundation

/// Which Drives the user has toggled on, by Drive ID, kept between launches. A Drive ID is
/// public (it tags every upload to 0G), so it may be kept in the clear; a Drive's name is
/// not, and is never kept.
@MainActor
public protocol MountToggles: AnyObject {
    /// The IDs of the Drives toggled on.
    var driveIDs: Set<String> { get set }
}

/// The toggles in the app's user defaults.
@MainActor
public final class DefaultsMountToggles: MountToggles {
    private static let key = "mountedDriveIDs"
    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    public var driveIDs: Set<String> {
        get { Set(defaults.stringArray(forKey: Self.key) ?? []) }
        set { defaults.set(newValue.sorted(), forKey: Self.key) }
    }
}
