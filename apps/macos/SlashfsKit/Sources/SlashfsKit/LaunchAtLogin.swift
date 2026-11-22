import Foundation

/// Where the login job stands with macOS, as `SMAppService.Status` says.
public enum LoginItemStatus: Equatable, Sendable {
    /// Registered and allowed: launchd runs the app at login and after a crash.
    case enabled
    /// Not registered.
    case notRegistered
    /// Registered, but the user turned it off in System Settings › Login Items.
    case requiresApproval
    /// The app has no such job, as when its plist is missing from the bundle.
    case notFound
}

/// The launchd job that runs the app at every login and again after a crash (SPEC §5.7).
/// The app implements it with `SMAppService.agent`; tests use a fake.
@MainActor
public protocol LoginItem: AnyObject {
    /// Where the job stands now.
    var status: LoginItemStatus { get }
    /// Registers the job. launchd starts it at once, and at every login from then on.
    func register() throws
    /// Unregisters the job. launchd stops it if it is running, so the job's own copy must
    /// only do this as it exits.
    func unregister() throws
    /// Starts the job if it isn't running, and says whether it runs now.
    func kickstart() -> Bool
    /// Opens System Settings at Login Items, where the user allows the job.
    func openSystemSettings()
}

/// Whether the user wants the app to open at login, kept between launches.
@MainActor
public protocol LaunchPreference: AnyObject {
    /// Whether the app opens at login. On until the user turns it off.
    var wantsLaunchAtLogin: Bool { get set }
}

/// The Launch at login setting in the app's user defaults.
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

/// What the model needs to show and change Launch at login: the job, the user's setting,
/// and whether this copy of the app is the one the job started.
@MainActor
public struct LaunchAtLoginSetup {
    public let item: any LoginItem
    public let preference: any LaunchPreference
    /// Whether launchd started this copy as the job.
    public let isJob: Bool

    public init(item: any LoginItem, preference: any LaunchPreference, isJob: Bool) {
        self.item = item
        self.preference = preference
        self.isJob = isJob
    }
}

/// What Settings shows for Launch at login.
public enum LaunchAtLoginState: Equatable, Sendable {
    /// The app opens at login, and again after a crash.
    case on
    /// The app opens only when the user opens it.
    case off
    /// The user wants it, but turned it off in System Settings › Login Items.
    case needsApproval
}

/// How a copy of the app goes on as it launches (SPEC §5.7). Only one copy runs, and the
/// job's copy is the one that should: launchd restarts it after a crash. A copy decides
/// before it touches the Keychain, a mount or a Writer Lease, since it may run next to
/// another for a moment.
public enum LaunchDecision: Equatable, Sendable {
    /// This copy runs the app.
    case run
    /// The job runs the app: this copy starts it, and stops.
    case handOff
    /// As ``handOff``, once this copy has registered the job, as at the first launch.
    case registerAndHandOff
    /// The job started, but the user turned Launch at login off: this copy unregisters the
    /// job, and stops.
    case unregisterAndStop
    /// Another copy runs the app already, so this one stops.
    case stop

    /// The decision for a copy that launchd started as the job (`isJob`) or that was opened
    /// another way, given the user's setting, the job's status and whether another copy of
    /// the app keeps running.
    public static func forThisCopy(
        isJob: Bool, wantsLaunchAtLogin: Bool, status: LoginItemStatus, anotherCopyRuns: Bool
    ) -> LaunchDecision {
        if isJob {
            guard wantsLaunchAtLogin else { return .unregisterAndStop }
            return anotherCopyRuns ? .stop : .run
        }
        // LaunchServices sends a Finder open to the running copy, but Xcode or a direct
        // exec can still start a second one.
        guard !anotherCopyRuns else { return .stop }
        guard wantsLaunchAtLogin else { return .run }
        switch status {
        case .enabled: return .handOff
        case .notRegistered: return .registerAndHandOff
        // The user turned the job off in System Settings, or the bundle has none: no copy
        // would run if this one stopped.
        case .requiresApproval, .notFound: return .run
        }
    }

    /// Carries the decision out with the login job `item`, and says whether this copy goes
    /// on to run the app. A copy that can't hand off runs the app itself, without restarts
    /// after a crash, so that some copy always does.
    @MainActor
    public func carryOut(with item: any LoginItem) -> Bool {
        switch self {
        case .run:
            return true
        case .stop:
            return false
        case .unregisterAndStop:
            // launchd may stop this copy as it unregisters; either way nothing has started.
            try? item.unregister()
            return false
        case .handOff, .registerAndHandOff:
            if self == .registerAndHandOff {
                // The job runs at once (`RunAtLoad`).
                try? item.register()
            }
            if item.kickstart() { return false }
            // launchd refuses a job whose bundle was rebuilt or updated since it was
            // registered ("Launch Constraint Violation"). Registering again while the new
            // copy runs fixed that in the spike (ADR-0013). The job isn't running, since
            // kickstarting it failed, so unregistering stops nothing.
            try? item.unregister()
            try? item.register()
            return !item.kickstart()
        }
    }
}

// MARK: - Launch at login in Settings

extension MenuModel {
    /// Reads where Launch at login stands again, as when Settings opens: the user may have
    /// changed it in System Settings meanwhile.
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

    /// Turns Launch at login on or off. Turned off in the job's own copy, the job goes only
    /// once the app quits (``stopLaunchingAtLoginIfTurnedOff()``), since unregistering it
    /// stops this very copy.
    public func setLaunchAtLogin(_ on: Bool) {
        guard let launch = launchSetup else { return }
        launchAtLoginProblem = nil
        launch.preference.wantsLaunchAtLogin = on
        do {
            switch (on, launch.item.status) {
            case (true, .enabled), (false, .notRegistered):
                break
            case (true, .requiresApproval):
                // Only the user can turn it back on there.
                launch.item.openSystemSettings()
            case (true, .notRegistered), (true, .notFound):
                try launch.item.register()
            case (false, _) where launch.isJob:
                // Unregistering would stop this very copy; it goes at quit.
                break
            case (false, _):
                try launch.item.unregister()
            }
        } catch {
            launchAtLoginProblem = Self.detail(of: error)
        }
        refreshLaunchAtLogin()
    }

    /// Unregisters the job if the user turned Launch at login off, as the app quits. It
    /// stops this copy if it is the job's, so call it last.
    public func stopLaunchingAtLoginIfTurnedOff() {
        guard let launch = launchSetup, !launch.preference.wantsLaunchAtLogin,
            launch.item.status != .notRegistered
        else { return }
        try? launch.item.unregister()
    }

    /// Opens System Settings at Login Items, where the user allows the app to open at login.
    public func openLoginItems() {
        launchSetup?.item.openSystemSettings()
    }

    /// What Settings says under "Launch at login".
    public var launchAtLoginDetail: String {
        switch launchAtLogin {
        case .on: String(localized: "Opens at login, and again if it crashes")
        case .off: String(localized: "Opens only when you open it")
        case .needsApproval: String(localized: "Allow slashfs in System Settings › Login Items")
        }
    }

    /// Why the last change to Launch at login failed, line by line, or none.
    public var launchAtLoginProblemLines: [String] {
        guard let launchAtLoginProblem else { return [] }
        return [String(localized: "Couldn’t change Launch at login"), Self.cut(launchAtLoginProblem)]
    }
}
