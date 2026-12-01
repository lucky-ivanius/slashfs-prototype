import Foundation

/// The Drives toggled on, kept between launches. Drive IDs are public, so they may be kept in
/// the clear. A Drive's name never is
@MainActor
public protocol MountToggles: AnyObject {
    var driveIDs: Set<String> { get set }
}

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
