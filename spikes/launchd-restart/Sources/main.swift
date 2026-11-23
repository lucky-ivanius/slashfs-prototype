// Throwaway spike for issue #54. A menu bar app that registers its own executable as an
// SMAppService.agent job and logs everything launchd and loginwindow do to it.
//
// Log: ~/Library/Logs/slashfs-launchd-spike.log, one line per event, appended with O_APPEND so a
// line written just before SIGKILL still lands.
//
// Signals used by measure.sh:
//   SIGUSR1  exit(1), an unsuccessful exit without a crash
//   SIGUSR2  abort(), an in-process crash, as a Rust panic=abort would be
//   SIGTERM  logged, then the app holds for HoldSeconds (heartbeat every 0.5 s) and exits 0
//
// Quit Apple Event: a plain Quit terminates at once. A quit with a logout, restart or shutdown
// reason replies terminateLater and holds for HoldSeconds, so the log shows how long it gets.
// `defaults write com.slashfs.spike.launchd HoldSeconds -int 60` sets the hold (default 60).

import AppKit
import ServiceManagement
import SwiftUI

let jobLabel = "com.slashfs.spike.launchd"
let plistName = "\(jobLabel).plist"

// MARK: - Log

func log(_ message: String) {
    let formatter = DateFormatter()
    formatter.locale = Locale(identifier: "en_US_POSIX")
    formatter.dateFormat = "yyyy-MM-dd'T'HH:mm:ss.SSSZ"
    let line = "\(formatter.string(from: Date())) pid=\(getpid()) \(message)\n"
    let path = FileManager.default.homeDirectoryForCurrentUser
        .appending(path: "Library/Logs/slashfs-launchd-spike.log").path
    let fd = open(path, O_WRONLY | O_APPEND | O_CREAT, 0o644)
    guard fd >= 0 else { return }
    line.utf8CString.withUnsafeBufferPointer { buf in
        _ = write(fd, buf.baseAddress, buf.count - 1)
    }
    close(fd)
}

func fourCC(_ value: UInt32) -> String {
    let bytes = [24, 16, 8, 0].map { UInt8((value >> $0) & 0xFF) }
    return String(bytes: bytes, encoding: .macOSRoman) ?? String(value)
}

func fourCC(_ string: String) -> UInt32 {
    string.utf8.reduce(0) { ($0 << 8) | UInt32($1) }
}

let startedByLaunchd = ProcessInfo.processInfo.environment["XPC_SERVICE_NAME"] == jobLabel

var holdSeconds: Double {
    let value = UserDefaults.standard.double(forKey: "HoldSeconds")
    return value > 0 ? value : 60
}

// MARK: - Probes run while the app holds off quitting

/// Runs Contents/MacOS/tls-probe, which GETs over rustls with the platform verifier and with
/// bundled roots, and returns its output on one line.
func runTLSProbe() -> String {
    let process = Process()
    process.executableURL = Bundle.main.bundleURL.appending(path: "Contents/MacOS/tls-probe")
    let pipe = Pipe()
    process.standardOutput = pipe
    process.standardError = pipe
    do {
        try process.run()
    } catch {
        return "spawn failed: \(error)"
    }
    process.waitUntilExit()
    let output = String(decoding: pipe.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
    return output.split(separator: "\n").joined(separator: " | ")
}

private func keychainQuery() -> [String: Any] { [
    kSecClass as String: kSecClassGenericPassword,
    kSecAttrService as String: "com.slashfs.spike.launchd",
    kSecAttrAccount as String: "probe",
] }

/// Makes sure the probe item exists, so a read during logout has something to find.
func writeKeychainProbe() {
    var item = keychainQuery()
    item[kSecValueData as String] = Data("probe".utf8)
    let status = SecItemAdd(item as CFDictionary, nil)
    log("keychain write status=\(status)")
}

func readKeychainProbe() -> String {
    var query = keychainQuery()
    query[kSecReturnData as String] = true
    var result: CFTypeRef?
    let status = SecItemCopyMatching(query as CFDictionary, &result)
    return status == errSecSuccess ? "ok" : "status=\(status)"
}

func statusName(_ status: SMAppService.Status) -> String {
    switch status {
    case .notRegistered: "notRegistered"
    case .enabled: "enabled"
    case .requiresApproval: "requiresApproval"
    case .notFound: "notFound"
    @unknown default: "unknown(\(status.rawValue))"
    }
}

// MARK: - Entry point

@main
enum Main {
    static func main() {
        let env = ProcessInfo.processInfo.environment
        let service = SMAppService.agent(plistName: plistName)
        log(
            "start ppid=\(getppid()) XPC_SERVICE_NAME=\(env["XPC_SERVICE_NAME"] ?? "-") "
                + "startedByLaunchd=\(startedByLaunchd) agent=\(statusName(service.status)) "
                + "os=\(ProcessInfo.processInfo.operatingSystemVersionString) "
                + "bundle=\(Bundle.main.bundlePath)")

        // measure.sh runs the executable with one of these to change the registration.
        if let command = CommandLine.arguments.dropFirst().first {
            do {
                switch command {
                case "--register": try service.register()
                case "--unregister": try service.unregister()
                case "--status": break
                default: log("unknown argument \(command)")
                }
                log("\(command) ok status=\(statusName(service.status))")
                print(statusName(service.status))
                exit(0)
            } catch {
                log("\(command) failed: \(error) status=\(statusName(service.status))")
                print("failed: \(error) status=\(statusName(service.status))")
                exit(1)
            }
        }

        // A copy opened from Finder hands off to the registered job and exits.
        if !startedByLaunchd && service.status == .enabled {
            let status = launchctl(["kickstart", "gui/\(getuid())/\(jobLabel)"])
            log("handoff kickstart exit=\(status); exiting 0")
            exit(0)
        }
        SpikeApp.main()
    }

    static func launchctl(_ arguments: [String]) -> Int32 {
        let process = Process()
        process.executableURL = URL(filePath: "/bin/launchctl")
        process.arguments = arguments
        do {
            try process.run()
            process.waitUntilExit()
            return process.terminationStatus
        } catch {
            log("launchctl failed to start: \(error)")
            return -1
        }
    }
}

struct SpikeApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) var delegate

    var body: some Scene {
        MenuBarExtra("slashfs spike", systemImage: "externaldrive.badge.checkmark") {
            Text("pid \(getpid()), \(startedByLaunchd ? "launchd job" : "not the job")")
            Button("Register agent") { delegate.register() }
            Button("Unregister agent") { delegate.unregister() }
            Button("Open Login Items settings") { SMAppService.openSystemSettingsLoginItems() }
            Divider()
            Button("Crash (abort)") { abort() }
            Button("Exit with status 1") { exit(1) }
            Button("Quit") { NSApp.terminate(nil) }
        }
    }
}

// MARK: - App delegate

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    private var signalSources: [DispatchSourceSignal] = []
    private var heartbeat: DispatchSourceTimer?
    private var holdStarted: Date?

    func applicationDidFinishLaunching(_ notification: Notification) {
        log("didFinishLaunching activationPolicy=\(NSApp.activationPolicy().rawValue)")
        writeKeychainProbe()
        log("keychain read \(readKeychainProbe()); rust-tls \(runTLSProbe())")
        for (number, name) in [
            (SIGTERM, "SIGTERM"), (SIGINT, "SIGINT"), (SIGHUP, "SIGHUP"),
            (SIGUSR1, "SIGUSR1"), (SIGUSR2, "SIGUSR2"),
        ] {
            signal(number, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
            source.setEventHandler { [weak self] in
                MainActor.assumeIsolated { self?.received(signal: number, name: name) }
            }
            source.resume()
            signalSources.append(source)
        }

        let workspace = NSWorkspace.shared.notificationCenter
        workspace.addObserver(
            forName: NSWorkspace.willPowerOffNotification, object: nil, queue: .main
        ) { _ in log("NSWorkspace.willPowerOffNotification") }
        workspace.addObserver(
            forName: NSWorkspace.sessionDidResignActiveNotification, object: nil, queue: .main
        ) { _ in log("NSWorkspace.sessionDidResignActiveNotification") }

        DispatchQueue.main.asyncAfter(deadline: .now() + 1) {
            let items = NSApp.windows.filter { $0.level == .statusBar || $0.className.contains("StatusBar") }
            log("statusBarWindows=\(items.count) frames=\(items.map { NSStringFromRect($0.frame) })")
        }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let event = NSAppleEventManager.shared().currentAppleEvent
        let reason = event?.attributeDescriptor(forKeyword: fourCC("why?"))?.enumCodeValue
        let senderPID = event?.attributeDescriptor(forKeyword: fourCC("spid"))?.int32Value
        let describedReason = reason.map(fourCC) ?? "none"
        log(
            "applicationShouldTerminate event=\(event.map { "\(fourCC($0.eventClass))/\(fourCC($0.eventID))" } ?? "none") "
                + "reason=\(describedReason) senderPID=\(senderPID.map(String.init) ?? "-")")

        // kAELogOut 'logo', kAEReallyLogOut 'rlgo', kAERestart 'rest', kAEShutDown 'shut',
        // kAEShowRestartDialog 'rrst', kAEShowShutdownDialog 'rsdn'.
        guard ["logo", "rlgo", "rest", "shut", "rrst", "rsdn"].contains(describedReason) else {
            return .terminateNow
        }
        startHold(reason: "quit event \(describedReason)") {
            log("replyToApplicationShouldTerminate(true)")
            NSApp.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    func applicationWillTerminate(_ notification: Notification) {
        log("applicationWillTerminate; exiting 0")
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        log("applicationShouldHandleReopen (another open of this app was routed here)")
        return true
    }

    private func received(signal number: Int32, name: String) {
        log("signal \(name)")
        switch number {
        case SIGUSR1:
            log("exit(1)")
            exit(1)
        case SIGUSR2:
            log("abort()")
            abort()
        case SIGTERM:
            startHold(reason: "SIGTERM") {
                log("exit(0) after SIGTERM hold")
                exit(0)
            }
        default:
            break
        }
    }

    private func startHold(reason: String, then finish: @escaping @MainActor () -> Void) {
        let hold = holdSeconds
        log("hold start (\(reason)) for \(hold) s")
        if holdStarted == nil {
            let started = Date()
            holdStarted = started
            // A Timer would sit in the default run-loop mode, which AppKit does not run after
            // terminateLater. A background dispatch timer runs whatever the main thread does.
            let timer = DispatchSource.makeTimerSource(queue: .global(qos: .userInitiated))
            nonisolated(unsafe) var tick = 0
            timer.schedule(deadline: .now() + 0.5, repeating: 0.5)
            timer.setEventHandler { @Sendable in
                tick += 1
                let elapsed = Date().timeIntervalSince(started)
                log(String(format: "alive t+%.1fs", elapsed))
                // Does the main thread still run work? (It must, to drive a Commit.)
                DispatchQueue.main.async {
                    log(String(format: "main ok t+%.1fs (asked at t+%.1fs)", Date().timeIntervalSince(started), elapsed))
                }
                // Does the network still work? (A Commit needs it.) URLSession, the Rust TLS
                // stack with each verifier, and the Keychain the Client reads its session from.
                if tick % 10 == 0 {
                    let url = URL(string: "https://www.apple.com/library/test/success.html")!
                    URLSession.shared.dataTask(with: url) { _, response, error in
                        let status = (response as? HTTPURLResponse)?.statusCode
                        log(String(format: "network t+%.1fs status=%@ error=%@",
                            Date().timeIntervalSince(started),
                            status.map(String.init) ?? "-",
                            error.map { "\(($0 as NSError).code)" } ?? "-"))
                    }.resume()
                    let probe = runTLSProbe()
                    log(String(format: "rust-tls t+%.1fs %@", Date().timeIntervalSince(started), probe))
                    log(String(format: "keychain t+%.1fs %@", Date().timeIntervalSince(started), readKeychainProbe()))
                }
            }
            timer.resume()
            heartbeat = timer
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + hold) {
            MainActor.assumeIsolated { finish() }
        }
    }

    func register() {
        let service = SMAppService.agent(plistName: plistName)
        do {
            try service.register()
            log("register ok status=\(statusName(service.status))")
        } catch {
            log("register failed: \(error) status=\(statusName(service.status))")
        }
    }

    func unregister() {
        let service = SMAppService.agent(plistName: plistName)
        do {
            try service.unregister()
            log("unregister ok status=\(statusName(service.status))")
        } catch {
            log("unregister failed: \(error)")
        }
    }
}
