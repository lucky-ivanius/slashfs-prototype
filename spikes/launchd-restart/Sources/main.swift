// Throwaway spike for issues #54 and #90. A menu bar app that registers its own executable as
// an SMAppService.agent job and logs everything launchd and loginwindow do to it.
//
// Log: ~/Library/Logs/slashfs-launchd-spike.log, one line per event, appended with O_APPEND so a
// line written just before SIGKILL still lands.
//
// #90, stopping the logout: the menu's "Pending" flag stands in for a Drive with something
// Pending. While it is on, a Quit Apple Event with a logout, restart or shut down reason gets
// `terminateCancel`, and the app logs for WaitSeconds (default 60):
//
//   - a TLS request through URLSession and one through tls-probe (reqwest 0.13 with
//     rustls-platform-verifier, the same verifier by hand, and built-in roots) at once and
//     every 5 s;
//   - a heartbeat every second, and whether the main thread still runs;
//   - every signal, so a SIGTERM shows, and a SIGKILL shows as the heartbeat stopping;
//   - the windows other processes put on screen, to see what macOS shows.
//
// Then it clears Pending and sends loginwindow the same request again, logging whether macOS
// allows it. A second request during the wait joins it, and the latest wins. With Pending off,
// every quit terminates at once, as the app does with nothing to upload.
//
//   notifyutil -p com.slashfs.spike.launchd.pending-on    (or pending-off) sets the flag
//   defaults write com.slashfs.spike.launchd WaitSeconds -int 20    shortens the wait
//   defaults write com.slashfs.spike.launchd DryRun -bool true      logs instead of sending again
//
// `measure.sh fake-logout` sends the app loginwindow's Quit Apple Event, to try all of this
// without ending the session.
//
// Signals used by measure.sh:
//   SIGUSR1  exit(1), an unsuccessful exit without a crash
//   SIGUSR2  abort(), an in-process crash, as a Rust panic=abort would be
//   SIGTERM  logged. With Pending on it is ignored, so launchd's SIGKILL shows; otherwise exit(0)
//
// #54's version, which held a logout with terminateLater, is in this branch's history.

import AppKit
import Carbon
import notify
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

/// "t+12.3s" since `start`, the time every wait line is measured from.
func since(_ start: Date) -> String {
    String(format: "t+%.1fs", Date().timeIntervalSince(start))
}

func fourCC(_ value: UInt32) -> String {
    let bytes = [24, 16, 8, 0].map { UInt8((value >> $0) & 0xFF) }
    return String(bytes: bytes, encoding: .macOSRoman) ?? String(value)
}

func fourCC(_ string: String) -> UInt32 {
    string.utf8.reduce(0) { ($0 << 8) | UInt32($1) }
}

let startedByLaunchd = ProcessInfo.processInfo.environment["XPC_SERVICE_NAME"] == jobLabel

var waitSeconds: Double {
    let value = UserDefaults.standard.double(forKey: "WaitSeconds")
    return value > 0 ? value : 60
}

// MARK: - Session requests

/// What loginwindow asks for, by the `why?` reason of its Quit Apple Event.
enum SessionRequest: String {
    case logOut = "log out"
    case restart
    case shutDown = "shut down"

    /// kAELogOut 'logo', kAEReallyLogOut 'rlgo', kAEShowRestartDialog 'rrst', kAERestart 'rest',
    /// kAEShowShutdownDialog 'rsdn', kAEShutDown 'shut'.
    init?(reason: String) {
        switch reason {
        case "logo", "rlgo": self = .logOut
        case "rrst", "rest": self = .restart
        case "rsdn", "shut": self = .shutDown
        default: return nil
        }
    }

    /// The event that asks loginwindow for this without its confirmation dialog: the user
    /// confirmed once already.
    var resendCode: String {
        switch self {
        case .logOut: "rlgo"
        case .restart: "rest"
        case .shutDown: "shut"
        }
    }
}

// MARK: - Sending the request again

/// loginwindow, addressed as Technical Q&A QA1134 does: the system process's serial number.
func loginwindowBySerialNumber() -> NSAppleEventDescriptor {
    var psn = ProcessSerialNumber(highLongOfPSN: 0, lowLongOfPSN: UInt32(kSystemProcess))
    return NSAppleEventDescriptor(
        descriptorType: DescType(typeProcessSerialNumber), bytes: &psn,
        length: MemoryLayout<ProcessSerialNumber>.size)!
}

func loginwindowByBundleID() -> NSAppleEventDescriptor {
    NSAppleEventDescriptor(bundleIdentifier: "com.apple.loginwindow")
}

/// Whether macOS lets this app send `code` to loginwindow, asked without a prompt.
/// 0 means allowed, -1743 not allowed, -1744 the user would be asked, -600 no such process.
func automationPermission(_ code: String) -> String {
    [("psn", loginwindowBySerialNumber()), ("bundle", loginwindowByBundleID())].map { name, target in
        guard let desc = target.aeDesc else { return "\(name)=no-desc" }
        let status = AEDeterminePermissionToAutomateTarget(
            desc, AEEventClass(kCoreEventClass), fourCC(code), false)
        return "\(name)=\(status)"
    }.joined(separator: " ")
}

/// Sends `code` to loginwindow and waits for its reply, off the main thread: the logout it
/// starts sends this app a Quit Apple Event, which the main thread must be free to answer.
/// The time it takes shows whether a permission prompt waited for the user.
nonisolated func sendToLoginwindow(_ code: String, start: Date) {
    log("resend \(since(start)) \(code) permission before: \(automationPermission(code))")
    for (name, target) in [("psn", loginwindowBySerialNumber()), ("bundle", loginwindowByBundleID())] {
        let event = NSAppleEventDescriptor(
            eventClass: AEEventClass(kCoreEventClass), eventID: fourCC(code),
            targetDescriptor: target, returnID: AEReturnID(kAutoGenerateReturnID),
            transactionID: AETransactionID(kAnyTransactionID))
        let sent = Date()
        do {
            _ = try event.sendEvent(options: [.waitForReply, .canInteract], timeout: 120)
            log(String(format: "resend %@ %@ via %@ ok after %.2f s", since(start), code, name,
                Date().timeIntervalSince(sent)))
            return
        } catch {
            let nsError = error as NSError
            log(String(format: "resend %@ %@ via %@ failed after %.2f s: %@ %ld", since(start), code,
                name, Date().timeIntervalSince(sent), nsError.domain, nsError.code))
            // Only a target that can't be found is worth another way of addressing it.
            guard nsError.code == procNotFound || nsError.code == connectionInvalid else { return }
        }
    }
}

// MARK: - Probes run during the wait

/// Runs Contents/MacOS/tls-probe and returns its output on one line.
nonisolated func runTLSProbe() -> String {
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

/// One GET through a new ephemeral URLSession, so no connection or TLS session carries over
/// from the last probe and macOS checks the certificate again.
nonisolated func probeURLSession(_ number: Int, start: Date) {
    let configuration = URLSessionConfiguration.ephemeral
    configuration.timeoutIntervalForRequest = 15
    configuration.urlCache = nil
    let session = URLSession(configuration: configuration)
    let url = URL(string: "https://www.apple.com/library/test/success.html")!
    let sent = Date()
    session.dataTask(with: url) { _, response, error in
        let ms = Int(Date().timeIntervalSince(sent) * 1000)
        if let error = error as NSError? {
            log("probe #\(number) \(since(start)) urlsession error \(error.domain) \(error.code) \(ms)ms")
        } else {
            let status = (response as? HTTPURLResponse)?.statusCode ?? 0
            log("probe #\(number) \(since(start)) urlsession ok \(status) \(ms)ms")
        }
        session.finishTasksAndInvalidate()
    }.resume()
}

nonisolated func probe(_ number: Int, start: Date) {
    log("probe #\(number) \(since(start)) start")
    probeURLSession(number, start: start)
    DispatchQueue.global(qos: .userInitiated).async {
        let rust = runTLSProbe()
        log("probe #\(number) \(since(start)) rust \(rust)")
        let keychain = readKeychainProbe()
        log("probe #\(number) \(since(start)) keychain \(keychain)")
    }
}

/// The on-screen windows of other processes, as "owner layer WxH name". Names need Screen
/// Recording permission, so they are usually empty; the owner and size are what tell a
/// loginwindow alert apart.
nonisolated func otherWindows() -> Set<String> {
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    return Set(list.compactMap { window in
        guard (window[kCGWindowOwnerPID as String] as? Int32) != getpid() else { return nil }
        let owner = window[kCGWindowOwnerName as String] as? String ?? "?"
        let layer = window[kCGWindowLayer as String] as? Int ?? 0
        let name = window[kCGWindowName as String] as? String ?? ""
        let bounds = window[kCGWindowBounds as String] as? [String: Double] ?? [:]
        return "\(owner) layer=\(layer) \(Int(bounds["Width"] ?? 0))x\(Int(bounds["Height"] ?? 0)) \"\(name)\""
    })
}

private func keychainQuery() -> [String: Any] { [
    kSecClass as String: kSecClassGenericPassword,
    kSecAttrService as String: "com.slashfs.spike.launchd",
    kSecAttrAccount as String: "probe",
] }

/// Makes sure the probe item exists, so a read during the wait has something to find.
func writeKeychainProbe() {
    var item = keychainQuery()
    item[kSecValueData as String] = Data("probe".utf8)
    let status = SecItemAdd(item as CFDictionary, nil)
    log("keychain write status=\(status)")
}

nonisolated func readKeychainProbe() -> String {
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
        MenuBarExtra(
            "slashfs spike",
            systemImage: delegate.isPending ? "externaldrive.badge.exclamationmark" : "externaldrive.badge.checkmark"
        ) {
            @Bindable var delegate = delegate
            Text("pid \(getpid()), \(startedByLaunchd ? "launchd job" : "not the job")")
            Toggle("Pending (stop logout, restart, shut down)", isOn: $delegate.isPending)
            if let wait = delegate.wait {
                Text("Stopped a \(wait.request.rawValue); asking again in \(Int(waitSeconds)) s from the stop")
            }
            Button("Log Automation permission") { delegate.logPermission() }
            Divider()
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

/// A stopped logout, restart or shut down, and the latest request that joined it.
struct Wait {
    let start: Date
    var request: SessionRequest
}

@MainActor
@Observable
final class AppDelegate: NSObject, NSApplicationDelegate {
    var isPending = false {
        didSet { if isPending != oldValue { log("pending \(isPending ? "on" : "off")") } }
    }
    private(set) var wait: Wait?

    @ObservationIgnored private var signalSources: [DispatchSourceSignal] = []
    @ObservationIgnored private var timers: [DispatchSourceTimer] = []
    @ObservationIgnored private var notifyTokens: [Int32] = []

    func applicationDidFinishLaunching(_ notification: Notification) {
        log("didFinishLaunching activationPolicy=\(NSApp.activationPolicy().rawValue)")
        writeKeychainProbe()
        log("keychain read \(readKeychainProbe()); rust-tls \(runTLSProbe())")
        logPermission()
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
        for (name, value) in [("pending-on", true), ("pending-off", false)] {
            var token: Int32 = 0
            notify_register_dispatch("\(jobLabel).\(name)", &token, .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.isPending = value }
            }
            notifyTokens.append(token)
        }

        let workspace = NSWorkspace.shared.notificationCenter
        workspace.addObserver(
            forName: NSWorkspace.willPowerOffNotification, object: nil, queue: .main
        ) { _ in log("NSWorkspace.willPowerOffNotification") }
        workspace.addObserver(
            forName: NSWorkspace.sessionDidResignActiveNotification, object: nil, queue: .main
        ) { _ in log("NSWorkspace.sessionDidResignActiveNotification") }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let event = NSAppleEventManager.shared().currentAppleEvent
        let reason = (event?.attributeDescriptor(forKeyword: fourCC("why?"))?.enumCodeValue).map(fourCC)
        let senderPID = event?.attributeDescriptor(forKeyword: fourCC("spid"))?.int32Value
        log(
            "applicationShouldTerminate event=\(event.map { "\(fourCC($0.eventClass))/\(fourCC($0.eventID))" } ?? "none") "
                + "reason=\(reason ?? "none") senderPID=\(senderPID.map(String.init) ?? "-") "
                + "pending=\(isPending)")

        guard let reason, let request = SessionRequest(reason: reason) else {
            log("terminateNow (not a session request)")
            return .terminateNow
        }
        if var running = wait {
            // A second request joins the running wait, and the latest one wins.
            log("\(since(running.start)) \(request.rawValue) joins the wait for \(running.request.rawValue); terminateCancel")
            running.request = request
            wait = running
            return .terminateCancel
        }
        guard isPending else {
            log("terminateNow (nothing pending)")
            return .terminateNow
        }
        startWait(for: request, reason: reason)
        return .terminateCancel
    }

    func applicationWillTerminate(_ notification: Notification) {
        log("applicationWillTerminate; exiting 0")
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        log("applicationShouldHandleReopen (another open of this app was routed here)")
        return true
    }

    func logPermission() {
        log("automation permission rlgo: \(automationPermission("rlgo")) "
            + "rest: \(automationPermission("rest")) shut: \(automationPermission("shut"))")
    }

    // MARK: The wait

    private func startWait(for request: SessionRequest, reason: String) {
        let start = Date()
        wait = Wait(start: start, request: request)
        let seconds = waitSeconds
        log("=== wait start: \(request.rawValue) (reason \(reason)) stopped with terminateCancel; "
            + "probes every 5 s for \(Int(seconds)) s, then the request is sent again ===")

        let baseline = otherWindows()
        for after in [0.5, 1, 2, 5, 10, 30] {
            DispatchQueue.global().asyncAfter(deadline: .now() + after) {
                let now = otherWindows()
                log("windows \(since(start)) new=\(now.subtracting(baseline).sorted()) "
                    + "gone=\(baseline.subtracting(now).sorted())")
            }
        }

        let probes = DispatchSource.makeTimerSource(queue: .global(qos: .userInitiated))
        nonisolated(unsafe) var number = 0
        probes.schedule(deadline: .now(), repeating: 5)
        probes.setEventHandler { @Sendable in
            guard Date().timeIntervalSince(start) <= seconds + 0.5 else { return }
            number += 1
            probe(number, start: start)
        }

        // Every second, and on past the wait, so a SIGKILL shows as the last heartbeat.
        let heartbeat = DispatchSource.makeTimerSource(queue: .global(qos: .userInitiated))
        heartbeat.schedule(deadline: .now() + 1, repeating: 1)
        heartbeat.setEventHandler { @Sendable in
            guard Date().timeIntervalSince(start) <= seconds + 30 else { return }
            let asked = since(start)
            log("alive \(asked)")
            // Does the main thread still run work? (It must, to drive a Commit.)
            DispatchQueue.main.async { log("main ok \(since(start)) (asked at \(asked))") }
        }
        for timer in [probes, heartbeat] {
            timer.resume()
            timers.append(timer)
        }

        DispatchQueue.main.asyncAfter(deadline: .now() + seconds + 2) { [weak self] in
            MainActor.assumeIsolated { self?.askAgain() }
        }
    }

    /// Nothing is Pending any more, so the app sends the latest request again, and its Quit
    /// Apple Event then terminates at once.
    private func askAgain() {
        guard let finished = wait else { return }
        wait = nil
        isPending = false
        let code = finished.request.resendCode
        log("=== \(since(finished.start)) wait end: nothing pending, sending \(finished.request.rawValue) (\(code)) again ===")
        let start = finished.start
        guard !UserDefaults.standard.bool(forKey: "DryRun") else {
            log("dry run: not sending; permission \(automationPermission(code))")
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            sendToLoginwindow(code, start: start)
        }
    }

    private func received(signal number: Int32, name: String) {
        let during = wait.map { " during the wait \(since($0.start))" } ?? ""
        log("signal \(name)\(during) pending=\(isPending)")
        switch number {
        case SIGUSR1:
            log("exit(1)")
            exit(1)
        case SIGUSR2:
            log("abort()")
            abort()
        case SIGTERM where wait == nil && !isPending:
            log("exit(0) after SIGTERM, nothing pending")
            exit(0)
        case SIGTERM:
            log("SIGTERM ignored while pending; launchd's SIGKILL ends the heartbeat")
        default:
            break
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
