import Foundation

public enum LoginItemStatus: Equatable, Sendable {
    case enabled
    case notRegistered
    case requiresApproval
    case notFound
}

@MainActor
/// The launchd job that runs the app at every login and again after a crash
public protocol LoginItem: AnyObject {
    var status: LoginItemStatus { get }
    func register() throws
    /// Stops the job if it is running, so the job's own copy must call it only as it exits
    func unregister() throws
    /// Starts the job if it isn't running, and says whether it runs now
    func kickstart() -> Bool
    func openSystemSettings()
}

@MainActor
public protocol LaunchPreference: AnyObject {
    var wantsLaunchAtLogin: Bool { get set }
}

@MainActor
public final class DefaultsLaunchPreference: LaunchPreference {
    private static let key = "launchAtLogin"
    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    public var wantsLaunchAtLogin: Bool {
        get { defaults.object(forKey: Self.key) as? Bool ?? true }
        set { defaults.set(newValue, forKey: Self.key) }
    }
}

@MainActor
public struct LaunchAtLoginSetup {
    public let item: any LoginItem
    public let preference: any LaunchPreference
    public let isJob: Bool

    public init(item: any LoginItem, preference: any LaunchPreference, isJob: Bool) {
        self.item = item
        self.preference = preference
        self.isJob = isJob
    }
}

public enum LaunchAtLoginState: Equatable, Sendable {
    case on
    case off
    case needsApproval
}

/// How a copy of the app goes on as it launches, so only the job's copy runs. Decide before
/// touching the Keychain or a mount
public enum LaunchDecision: Equatable, Sendable {
    case run
    case handOff
    case registerAndHandOff
    case unregisterAndStop
    case stop

    public static func forThisCopy(
        isJob: Bool, wantsLaunchAtLogin: Bool, status: LoginItemStatus, anotherCopyRuns: Bool
    ) -> LaunchDecision {
        if isJob {
            guard wantsLaunchAtLogin else { return .unregisterAndStop }
            return anotherCopyRuns ? .stop : .run
        }
        guard !anotherCopyRuns else { return .stop }
        guard wantsLaunchAtLogin else { return .run }
        switch status {
        case .enabled: return .handOff
        case .notRegistered: return .registerAndHandOff
        case .requiresApproval, .notFound: return .run
        }
    }

    @MainActor
    /// Returns whether this copy runs the app. A copy that can't hand off runs it itself, so
    /// some copy always does
    public func carryOut(with item: any LoginItem) -> Bool {
        switch self {
        case .run:
            return true
        case .stop:
            return false
        case .unregisterAndStop:
            try? item.unregister()
            return false
        case .handOff, .registerAndHandOff:
            if self == .registerAndHandOff {
                try? item.register()
            }
            if item.kickstart() { return false }
            try? item.unregister()
            try? item.register()
            return !item.kickstart()
        }
    }
}

extension MenuModel {
    public func refreshLaunchAtLogin() {
        guard let launch = launchSetup else {
            launchAtLogin = .off
            return
        }
        guard launch.preference.wantsLaunchAtLogin else {
            launchAtLogin = .off
            return
        }
        launchAtLogin =
            switch launch.item.status {
            case .enabled: .on
            case .requiresApproval: .needsApproval
            case .notRegistered, .notFound: .off
            }
    }

    /// Turned off in the job's own copy, the job is unregistered only at quit, since
    /// unregistering stops this copy
    public func setLaunchAtLogin(_ on: Bool) {
        guard let launch = launchSetup else { return }
        launchAtLoginProblem = nil
        launch.preference.wantsLaunchAtLogin = on
        do {
            switch (on, launch.item.status) {
            case (true, .enabled), (false, .notRegistered):
                break
            case (true, .requiresApproval):
                launch.item.openSystemSettings()
            case (true, .notRegistered), (true, .notFound):
                try launch.item.register()
            case (false, _) where launch.isJob:
                break
            case (false, _):
                try launch.item.unregister()
            }
        } catch {
            launchAtLoginProblem = Self.detail(of: error)
        }
        refreshLaunchAtLogin()
    }

    /// Stops this copy if it is the job's, so call it last as the app quits
    public func stopLaunchingAtLoginIfTurnedOff() {
        guard let launch = launchSetup, !launch.preference.wantsLaunchAtLogin,
            launch.item.status != .notRegistered
        else { return }
        try? launch.item.unregister()
    }

    public func openLoginItems() {
        launchSetup?.item.openSystemSettings()
    }

    public var launchAtLoginDetail: String {
        switch launchAtLogin {
        case .on: String(localized: "Opens at login, and again if it crashes")
        case .off: String(localized: "Opens only when you open it")
        case .needsApproval: String(localized: "Allow slashfs in System Settings › Login Items")
        }
    }

    public var launchAtLoginProblemLines: [String] {
        guard let launchAtLoginProblem else { return [] }
        return [String(localized: "Couldn’t change Launch at login"), Self.cut(launchAtLoginProblem)]
    }
}
