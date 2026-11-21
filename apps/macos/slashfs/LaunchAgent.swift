import AppKit
import ServiceManagement
import SlashfsKit

/// The launchd job that runs the app at every login and again after a crash (SPEC §5.7,
/// ADR-0013): `Contents/Library/LaunchAgents/<bundle ID>.agent.plist`, which the build writes
/// from `Config/LaunchAgent.plist` and registers through `SMAppService.agent`. Its plist sets
/// `KeepAlive = {SuccessfulExit: false}`, so every deliberate stop must exit 0.
enum LaunchAgent {
    /// The job's label: the bundle ID with `.agent`, so the Debug and Release builds have a
    /// job each.
    static var label: String {
        "\(Bundle.main.bundleIdentifier ?? "com.slashfs.app").agent"
    }

    /// The job's plist, in `Contents/Library/LaunchAgents`.
    static var plistName: String { "\(label).plist" }

    /// Whether launchd started this copy as the job. launchd sets `XPC_SERVICE_NAME` to the
    /// job's label; LaunchServices sets it to `application.<bundle ID>.…`.
    static var isThisProcess: Bool {
        ProcessInfo.processInfo.environment["XPC_SERVICE_NAME"] == label
    }

    /// Decides, before anything touches the Keychain, a mount or a Writer Lease, whether this
    /// copy runs the app, and exits 0 if it doesn't: it hands off to the job, or another
    /// copy runs already.
    @MainActor
    static func runHereOrStop() {
        let item = AgentLoginItem()
        let decision = LaunchDecision.at(
            isJob: isThisProcess,
            wantsLaunchAtLogin: DefaultsLaunchPreference().wantsLaunchAtLogin,
            status: item.status,
            // A copy that hands off to the job exits within moments of starting it, so the
            // job's copy gives it that long.
            anotherCopyRuns: anotherCopyRuns(waiting: isThisProcess ? .seconds(2) : .zero))
        switch decision {
        case .run:
            return
        case .stop:
            exit(0)
        case .unregisterAndStop:
            // launchd may stop this copy as it unregisters; either way nothing has started.
            try? item.unregister()
            exit(0)
        case .handOff, .registerAndHandOff:
            if decision == .registerAndHandOff {
                // The job runs at once (`RunAtLoad`).
                try? item.register()
            }
            if kickstart() { exit(0) }
            // launchd refuses a job whose bundle was rebuilt or updated since it was
            // registered ("Launch Constraint Violation"). Registering again while the new
            // copy runs fixes that (ADR-0013, spike findings).
            try? item.unregister()
            try? item.register()
            if kickstart() { exit(0) }
            // No job would run the app, so this copy does, without restarts after a crash.
        }
    }

    /// Starts the job if it isn't running, and says whether it runs now.
    private static func kickstart() -> Bool {
        let launchctl = Process()
        launchctl.executableURL = URL(filePath: "/bin/launchctl")
        launchctl.arguments = ["kickstart", "gui/\(getuid())/\(label)"]
        launchctl.standardOutput = FileHandle.nullDevice
        launchctl.standardError = FileHandle.nullDevice
        do {
            try launchctl.run()
        } catch {
            return false
        }
        launchctl.waitUntilExit()
        return launchctl.terminationStatus == 0
    }

    /// Whether another copy of this build is running, and still is after `waiting`.
    @MainActor
    private static func anotherCopyRuns(waiting: Duration) -> Bool {
        let giveUp = ContinuousClock.now + waiting
        while true {
            guard otherCopies() else { return false }
            guard ContinuousClock.now < giveUp else { return true }
            // Lets LaunchServices tell this process about copies that ended.
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        }
    }

    private static func otherCopies() -> Bool {
        guard let bundleID = Bundle.main.bundleIdentifier else { return false }
        let me = getpid()
        return NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).contains {
            $0.processIdentifier != me && !$0.isTerminated && kill($0.processIdentifier, 0) == 0
        }
    }
}

/// The job, through `SMAppService.agent`.
@MainActor
final class AgentLoginItem: LoginItem {
    private let service = SMAppService.agent(plistName: LaunchAgent.plistName)

    var status: LoginItemStatus {
        switch service.status {
        case .enabled: .enabled
        case .requiresApproval: .requiresApproval
        case .notFound: .notFound
        case .notRegistered: .notRegistered
        @unknown default: .notRegistered
        }
    }

    func register() throws {
        try service.register()
    }

    func unregister() throws {
        try service.unregister()
    }

    func openSystemSettings() {
        SMAppService.openSystemSettingsLoginItems()
    }
}
