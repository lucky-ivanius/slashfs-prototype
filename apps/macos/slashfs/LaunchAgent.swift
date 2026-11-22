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

    /// The job, the user's setting for it, and whether this copy is the job's.
    @MainActor
    static func setup() -> LaunchAtLoginSetup {
        LaunchAtLoginSetup(item: AgentLoginItem(), preference: DefaultsLaunchPreference(), isJob: isThisProcess)
    }

    /// Decides, before anything touches the Keychain, a mount or a Writer Lease, whether this
    /// copy runs the app, and exits 0 if it doesn't: it hands off to the job, or another
    /// copy runs already.
    @MainActor
    static func runHereOrStop() {
        let setup = setup()
        let decision = LaunchDecision.forThisCopy(
            isJob: setup.isJob,
            wantsLaunchAtLogin: setup.preference.wantsLaunchAtLogin,
            status: setup.item.status,
            // A copy that hands off to the job exits within moments of starting it, so the
            // job's copy gives it that long.
            anotherCopyRuns: anotherCopyRuns(waiting: setup.isJob ? .seconds(2) : .zero))
        if !decision.carryOut(with: setup.item) {
            exit(0)
        }
    }

    /// Starts the job if it isn't running, and says whether it runs now. Kickstarting a job
    /// that runs already succeeds.
    ///
    /// `launchctl kickstart` exits 0 once launchd has scheduled the start, even when the
    /// start then fails, as with a "Launch Constraint Violation" after a rebuild: launchd
    /// kills each try and retries every 10 s. So this waits until the job has a process.
    fileprivate static func kickstart() -> Bool {
        guard launchctl(["kickstart", "gui/\(getuid())/\(label)"])?.status == 0 else { return false }
        let giveUp = ContinuousClock.now + .seconds(3)
        while ContinuousClock.now < giveUp {
            if jobHasProcess() { return true }
            Thread.sleep(forTimeInterval: 0.1)
        }
        return false
    }

    /// Whether launchd runs the job now: `launchctl print` lists a `pid` for it.
    private static func jobHasProcess() -> Bool {
        guard let print = launchctl(["print", "gui/\(getuid())/\(label)"]), print.status == 0 else {
            return false
        }
        return print.output.split(separator: "\n").contains {
            $0.trimmingCharacters(in: .whitespaces).hasPrefix("pid = ")
        }
    }

    /// Runs `launchctl` with `arguments`, and returns its exit status and output.
    private static func launchctl(_ arguments: [String]) -> (status: Int32, output: String)? {
        let process = Process()
        process.executableURL = URL(filePath: "/bin/launchctl")
        process.arguments = arguments
        let pipe = Pipe()
        process.standardOutput = pipe
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return nil
        }
        // Read before waiting, so a full pipe can't stall launchctl.
        let output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        process.waitUntilExit()
        return (process.terminationStatus, output)
    }

    /// Whether another copy of this build is running, and still is after `waiting`.
    @MainActor
    private static func anotherCopyRuns(waiting: Duration) -> Bool {
        let giveUp = ContinuousClock.now + waiting
        while true {
            guard anotherCopyIsAlive() else { return false }
            guard ContinuousClock.now < giveUp else { return true }
            // Lets LaunchServices tell this process about copies that ended.
            RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.05))
        }
    }

    private static func anotherCopyIsAlive() -> Bool {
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

    func kickstart() -> Bool {
        LaunchAgent.kickstart()
    }

    func openSystemSettings() {
        SMAppService.openSystemSettingsLoginItems()
    }
}
