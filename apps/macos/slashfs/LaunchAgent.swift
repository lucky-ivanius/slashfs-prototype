import AppKit
import ServiceManagement
import SlashfsKit

enum LaunchAgent {
    static var label: String {
        "\(Bundle.main.bundleIdentifier ?? "com.slashfs.app").agent"
    }

    static var plistName: String { "\(label).plist" }

    static var isThisProcess: Bool {
        ProcessInfo.processInfo.environment["XPC_SERVICE_NAME"] == label
    }

    @MainActor
    static func setup() -> LaunchAtLoginSetup {
        LaunchAtLoginSetup(item: AgentLoginItem(), preference: DefaultsLaunchPreference(), isJob: isThisProcess)
    }

    @MainActor
    /// Exits 0 unless this copy should run the app. Call it before anything touches the Keychain
    /// or a mount
    static func runHereOrStop() {
        let setup = setup()
        let decision = LaunchDecision.forThisCopy(
            isJob: setup.isJob,
            wantsLaunchAtLogin: setup.preference.wantsLaunchAtLogin,
            status: setup.item.status,
            anotherCopyRuns: anotherCopyRuns(waiting: setup.isJob ? .seconds(2) : .zero))
        if !decision.carryOut(with: setup.item) {
            exit(0)
        }
    }

    /// Waits up to 3 s for the job to have a process, since `launchctl kickstart` exits 0
    /// even when the start then fails
    fileprivate static func kickstart() -> Bool {
        guard launchctl(["kickstart", "gui/\(getuid())/\(label)"])?.status == 0 else { return false }
        let giveUp = ContinuousClock.now + .seconds(3)
        while ContinuousClock.now < giveUp {
            if jobHasProcess() { return true }
            Thread.sleep(forTimeInterval: 0.1)
        }
        return false
    }

    private static func jobHasProcess() -> Bool {
        guard let print = launchctl(["print", "gui/\(getuid())/\(label)"]), print.status == 0 else {
            return false
        }
        return print.output.split(separator: "\n").contains {
            $0.trimmingCharacters(in: .whitespaces).hasPrefix("pid = ")
        }
    }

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
        let output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
        process.waitUntilExit()
        return (process.terminationStatus, output)
    }

    @MainActor
    private static func anotherCopyRuns(waiting: Duration) -> Bool {
        let giveUp = ContinuousClock.now + waiting
        while true {
            guard anotherCopyIsAlive() else { return false }
            guard ContinuousClock.now < giveUp else { return true }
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
