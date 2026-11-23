// Throwaway spike for issues #54 and #90. A menu bar app that registers its own executable as an
// SMAppService.agent job and logs everything launchd and loginwindow do to it.
//
// Log: ~/Library/Logs/slashfs-stop-logout-spike.log, one line per event, appended with O_APPEND so
// a line written just before SIGKILL still lands. (#54's runs are in slashfs-launchd-spike.log.)
//
// #90, stopping the logout: with "Pending" on (`defaults write com.slashfs.spike.launchd Pending
// -bool YES`, or the menu), a Quit Apple Event with a logout, restart or shut down reason gets
// `.terminateCancel`. The app then opens a wait window and, from the cancel on, logs:
//   - a heartbeat every 1 s from a background queue, and whether the main queue answers;
//   - every 5 s for 60 s: URLSession, and tls-probe (reqwest 0.13, rustls with the platform
//     verifier, rustls with built-in roots);
//   - every SIGTERM, which it ignores during the wait so the log shows when SIGKILL comes;
//   - the on-screen windows of other processes, to show what macOS put up.
// After ResendAfterSeconds (default 60) it sends the same Apple Event back to the process that
// sent the quit (loginwindow), logs the Automation (TCC) status before and after, and lets the
// next quit through. With Pending off, every quit terminates at once.
//
// Other settings: `DockIconWhilePending -bool YES` makes the app a regular app (Dock icon) while
// Pending is on, in case loginwindow treats a menu bar app's cancel differently.
//
// Signals used by measure.sh:
//   SIGUSR1  exit(1), an unsuccessful exit without a crash
//   SIGUSR2  abort(), an in-process crash, as a Rust panic=abort would be
//   SIGTERM  exit(0), except during the wait

import AppKit
import CoreServices
import Darwin
import ServiceManagement
import SwiftUI

let jobLabel = "com.slashfs.spike.launchd"
let plistName = "\(jobLabel).plist"
let logPath = FileManager.default.homeDirectoryForCurrentUser
    .appending(path: "Library/Logs/slashfs-stop-logout-spike.log").path

// MARK: - Log

func log(_ message: String) {
    let formatter = DateFormatter()
    formatter.locale = Locale(identifier: "en_US_POSIX")
    formatter.dateFormat = "yyyy-MM-dd'T'HH:mm:ss.SSSZ"
    let line = "\(formatter.string(from: Date())) pid=\(getpid()) \(message)\n"
    let fd = open(logPath, O_WRONLY | O_APPEND | O_CREAT, 0o644)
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

enum Settings {
    static var pending: Bool { UserDefaults.standard.bool(forKey: "Pending") }
    static var dockIconWhilePending: Bool { UserDefaults.standard.bool(forKey: "DockIconWhilePending") }
    /// What the app does once the wait is over: `quit` exits by itself, `event` sends the
    /// stopped request back to loginwindow.
    static var finishBy: String { UserDefaults.standard.string(forKey: "FinishBy") ?? "quit" }
    static var resendAfter: Double {
        let value = UserDefaults.standard.double(forKey: "ResendAfterSeconds")
        return value > 0 ? value : 60
    }
}

/// kAELogOut, kAEReallyLogOut, kAEShowRestartDialog, kAERestart, kAEShowShutdownDialog,
/// kAEShutDown: the reasons loginwindow puts in the Quit Apple Event.
let sessionReasons = ["logo", "rlgo", "rrst", "rest", "rsdn", "shut"]

func verb(for reason: String) -> String {
    switch reason {
    case "rrst", "rest": "restarting"
    case "rsdn", "shut": "shutting down"
    default: "logging out"
    }
}

// MARK: - Probes

/// Runs Contents/MacOS/tls-probe (reqwest, rustls with the platform verifier, rustls with
/// built-in roots) and returns its output on one line.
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

/// One URLSession GET; logs the status or the NSError code with its elapsed time.
func probeURLSession(label: String) {
    let url = URL(string: "https://www.apple.com/library/test/success.html")!
    let started = Date()
    var request = URLRequest(url: url)
    request.timeoutInterval = 10
    request.cachePolicy = .reloadIgnoringLocalAndRemoteCacheData
    URLSession.shared.dataTask(with: request) { _, response, error in
        let ms = Int(Date().timeIntervalSince(started) * 1000)
        if let error = error as NSError? {
            log("\(label) urlsession error \(error.domain) \(error.code) \(ms)ms")
        } else {
            let status = (response as? HTTPURLResponse)?.statusCode ?? -1
            log("\(label) urlsession ok \(status) \(ms)ms")
        }
    }.resume()
}

/// The on-screen windows of other processes, as `owner(layer)×count`. Window titles need Screen
/// Recording permission, so only owners and layers show.
func otherWindows() -> String {
    guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
        as? [[String: Any]]
    else { return "unavailable" }
    let skip: Set<String> = ["Window Server", "WindowServer", "Dock", "Control Center", "SystemUIServer", "Spotlight"]
    var counts: [String: Int] = [:]
    for window in list {
        let pid = window[kCGWindowOwnerPID as String] as? Int32
        let owner = window[kCGWindowOwnerName as String] as? String ?? "?"
        let layer = window[kCGWindowLayer as String] as? Int ?? 0
        guard pid != getpid(), !skip.contains(owner), layer != 25 else { continue }
        counts["\(owner)(\(layer))", default: 0] += 1
    }
    return counts.isEmpty ? "none" : counts.sorted { $0.key < $1.key }.map { "\($0.key)×\($0.value)" }.joined(separator: " ")
}

/// The executable name of `pid`, such as `loginwindow`.
func processName(_ pid: pid_t) -> String {
    var buffer = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
    guard proc_pidpath(pid, &buffer, UInt32(buffer.count)) > 0 else { return "?" }
    let path = String(decoding: buffer.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self)
    return URL(filePath: path).lastPathComponent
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
                + "pending=\(Settings.pending) dockIconWhilePending=\(Settings.dockIconWhilePending) finishBy=\(Settings.finishBy) "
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
    @AppStorage("Pending") private var pending = false
    @AppStorage("DockIconWhilePending") private var dockIcon = false

    var body: some Scene {
        MenuBarExtra("slashfs spike", systemImage: pending ? "externaldrive.badge.timemachine" : "externaldrive.badge.checkmark") {
            Text("pid \(getpid()), \(startedByLaunchd ? "launchd job" : "not the job")")
            Toggle("Pending (stop logout, restart, shut down)", isOn: $pending)
            Toggle("Dock icon while Pending", isOn: $dockIcon)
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

/// A request the app stopped: what loginwindow asked for, who asked, and when the app said no.
/// Time since `started`, as the log writes it: `t+12.3s`.
func since(_ started: Date) -> String {
    String(format: "t+%.1fs", Date().timeIntervalSince(started))
}

struct StoppedRequest {
    var reason: String
    var senderPID: pid_t?
    var senderName: String
    let started: Date

    func t() -> String { since(started) }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    private var signalSources: [DispatchSourceSignal] = []
    private var timers: [DispatchSourceTimer] = []
    private var window: NSWindow?
    private var headingLabel: NSTextField?
    private var statusLabel: NSTextField?
    private var sendButton: NSButton?

    /// The request being held, from the cancel until the app sends it again.
    private var stopped: StoppedRequest?
    /// Set once the app sent the request again: from then on every quit and SIGTERM ends it.
    private var released = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        log("didFinishLaunching activationPolicy=\(NSApp.activationPolicy().rawValue)")
        log("startup tls \(runTLSProbe())")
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
        for name in [
            NSWorkspace.willPowerOffNotification,
            NSWorkspace.sessionDidResignActiveNotification,
            NSWorkspace.sessionDidBecomeActiveNotification,
        ] {
            workspace.addObserver(forName: name, object: nil, queue: .main) { note in
                log("NSWorkspace \(note.name.rawValue)")
            }
        }

        // `defaults write` from measure.sh posts no notification in this process, so poll.
        let policyTimer = DispatchSource.makeTimerSource(queue: .main)
        policyTimer.schedule(deadline: .now(), repeating: 1)
        policyTimer.setEventHandler { [weak self] in
            MainActor.assumeIsolated { self?.applyActivationPolicy() }
        }
        policyTimer.resume()
        timers.append(policyTimer)
    }

    private func applyActivationPolicy() {
        let policy: NSApplication.ActivationPolicy =
            Settings.pending && Settings.dockIconWhilePending ? .regular : .accessory
        guard NSApp.activationPolicy() != policy else { return }
        NSApp.setActivationPolicy(policy)
        log("activationPolicy=\(policy.rawValue) pending=\(Settings.pending)")
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        let event = NSAppleEventManager.shared().currentAppleEvent
        let reason = (event?.attributeDescriptor(forKeyword: fourCC("why?"))?.enumCodeValue).map(fourCC) ?? "none"
        let senderPID = event?.attributeDescriptor(forKeyword: fourCC("spid"))?.int32Value
        let senderName = senderPID.map(processName) ?? "-"
        let described = event.map { "\(fourCC($0.eventClass))/\(fourCC($0.eventID))" } ?? "none"
        let at = stopped.map { " \($0.t())" } ?? ""
        log(
            "applicationShouldTerminate\(at) event=\(described) reason=\(reason) "
                + "senderPID=\(senderPID.map(String.init) ?? "-") (\(senderName))")

        guard sessionReasons.contains(reason), Settings.pending, !released else {
            log("terminateNow (pending=\(Settings.pending) released=\(released))")
            return .terminateNow
        }
        if var request = stopped {
            // A second request joins the running wait; the latest one wins.
            log("terminateCancel \(request.t()): joins the wait, reason \(request.reason) -> \(reason)")
            request.reason = reason
            if let senderPID {
                request.senderPID = senderPID
                request.senderName = senderName
            }
            stopped = request
            showWindow()
        } else {
            let request = StoppedRequest(reason: reason, senderPID: senderPID, senderName: senderName, started: Date())
            stopped = request
            log("terminateCancel t+0.0s: stopping \(reason); activationPolicy=\(NSApp.activationPolicy().rawValue)")
            startWait(request)
        }
        return .terminateCancel
    }

    func applicationWillTerminate(_ notification: Notification) {
        log("applicationWillTerminate\(stopped.map { " \($0.t())" } ?? ""); exiting 0")
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        log("applicationShouldHandleReopen (another open of this app was routed here)")
        return true
    }

    private func received(signal number: Int32, name: String) {
        switch number {
        case SIGUSR1:
            log("signal \(name); exit(1)")
            exit(1)
        case SIGUSR2:
            log("signal \(name); abort()")
            abort()
        case SIGTERM:
            if let stopped, !released {
                log("signal SIGTERM \(stopped.t()) during the wait; ignored, waiting for SIGKILL")
            } else {
                log("signal SIGTERM\(stopped.map { " \($0.t())" } ?? ""); exit(0)")
                exit(0)
            }
        default:
            log("signal \(name)")
        }
    }

    // MARK: The wait

    private func startWait(_ request: StoppedRequest) {
        let started = request.started

        // Heartbeat from a background queue, and whether the main queue still runs work.
        let heartbeat = DispatchSource.makeTimerSource(queue: .global(qos: .userInitiated))
        heartbeat.schedule(deadline: .now() + 1, repeating: 1)
        heartbeat.setEventHandler { @Sendable in
            let asked = since(started)
            log("alive \(asked)")
            DispatchQueue.main.async { log("main ok \(since(started)) (asked at \(asked))") }
        }

        // TLS every 5 s from the cancel, for ResendAfterSeconds. One probe at a time.
        let probeQueue = DispatchQueue(label: "probe")
        let rounds = Int(Settings.resendAfter / 5)
        let probes = DispatchSource.makeTimerSource(queue: probeQueue)
        nonisolated(unsafe) var round = 0
        probes.schedule(deadline: .now(), repeating: 5)
        probes.setEventHandler { @Sendable in
            guard round <= rounds else { return }
            round += 1
            let asked = since(started)
            probeURLSession(label: "probe \(asked)")
            log("probe \(asked) tls \(runTLSProbe()) (done at \(since(started)))")
        }

        // What macOS shows: other processes' windows shortly after the cancel.
        for delay in [0.5, 2.0, 5.0, 15.0] {
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) {
                log("windows \(since(started)) \(otherWindows())")
            }
        }

        heartbeat.resume()
        probes.resume()
        timers += [heartbeat, probes]

        showWindow()
        DispatchQueue.main.asyncAfter(deadline: .now() + Settings.resendAfter) {
            MainActor.assumeIsolated { self.sendAgain() }
        }
        let tick = DispatchSource.makeTimerSource(queue: .main)
        tick.schedule(deadline: .now(), repeating: 1)
        tick.setEventHandler {
            MainActor.assumeIsolated { self.updateStatus() }
        }
        tick.resume()
        timers.append(tick)
    }

    /// Sends the stopped request back to whoever sent the quit, once, off the main queue: the
    /// send may wait on an Automation prompt, and loginwindow answers with a quit to this app.
    private func sendAgain() {
        guard let request = stopped, !released else { return }
        released = true
        updateStatus()
        if Settings.finishBy == "quit" {
            // Nothing is Pending any more: quit, and see whether loginwindow's logout goes on
            // by itself while its "interrupted logout" alert is up.
            log("finish \(request.t()): quitting by itself (FinishBy=quit)")
            NSApp.terminate(nil)
            return
        }
        let reason = request.reason
        let pid = request.senderPID
        let senderName = request.senderName
        let started = request.started
        guard let pid else {
            log("resend \(request.t()) skipped: the quit had no sender pid")
            return
        }
        DispatchQueue.global(qos: .userInitiated).async {
            let target = NSAppleEventDescriptor(processIdentifier: pid)
            let eventClass = fourCC("aevt")
            let eventID = fourCC(reason)
            log("resend \(since(started)) \(reason) to pid \(pid) (\(senderName)): checking permission")
            var stepStarted = Date()
            let before = AEDeterminePermissionToAutomateTarget(target.aeDesc, eventClass, eventID, false)
            log(String(format: "resend \(since(started)) permission before=\(before) in %.2fs", Date().timeIntervalSince(stepStarted)))
            let event = NSAppleEventDescriptor.appleEvent(
                withEventClass: eventClass, eventID: eventID, targetDescriptor: target,
                returnID: AEReturnID(kAutoGenerateReturnID), transactionID: AETransactionID(kAnyTransactionID))
            stepStarted = Date()
            do {
                _ = try event.sendEvent(options: [.noReply], timeout: 30)
                log(String(format: "resend \(since(started)) sent ok in %.2fs", Date().timeIntervalSince(stepStarted)))
            } catch {
                let nsError = error as NSError
                log(String(format: "resend \(since(started)) failed in %.2fs: \(nsError.domain) \(nsError.code)", Date().timeIntervalSince(stepStarted)))
            }
            let after = AEDeterminePermissionToAutomateTarget(target.aeDesc, eventClass, eventID, false)
            log("resend \(since(started)) permission after=\(after)")
        }
    }

    private func showWindow() {
        guard let request = stopped else { return }
        let title = "Uploading before \(verb(for: request.reason))"
        if window == nil {
            let heading = NSTextField(labelWithString: title)
            heading.font = .boldSystemFont(ofSize: 15)
            let body = NSTextField(wrappingLabelWithString:
                "Spike #90: the app stopped the request (\(request.reason)). After \(Int(Settings.resendAfter)) s it \(Settings.finishBy == "quit" ? "quits" : "sends it again") by itself.")
            let status = NSTextField(labelWithString: "")
            status.font = .monospacedDigitSystemFont(ofSize: 12, weight: .regular)
            let button = NSButton(title: Settings.finishBy == "quit" ? "Quit Now" : "Send It Again Now", target: self, action: #selector(sendAgainNow))
            let stack = NSStackView(views: [heading, body, status, button])
            stack.orientation = .vertical
            stack.alignment = .leading
            stack.spacing = 10
            stack.edgeInsets = NSEdgeInsets(top: 20, left: 20, bottom: 20, right: 20)
            let window = NSWindow(
                contentRect: NSRect(x: 0, y: 0, width: 380, height: 160),
                styleMask: [.titled], backing: .buffered, defer: false)
            window.title = "slashfs spike"
            window.contentView = stack
            window.isReleasedWhenClosed = false
            window.level = .floating
            window.center()
            self.window = window
            headingLabel = heading
            statusLabel = status
            sendButton = button
        }
        headingLabel?.stringValue = title
        updateStatus()
        window?.makeKeyAndOrderFront(nil)
        NSApp.activate()
    }

    @objc private func sendAgainNow() {
        log("\(sendButton?.title ?? "button") clicked\(stopped.map { " \($0.t())" } ?? "")")
        sendAgain()
    }

    private func updateStatus() {
        guard let request = stopped else { return }
        let elapsed = Int(Date().timeIntervalSince(request.started))
        sendButton?.isEnabled = !released
        statusLabel?.stringValue = released
            ? "t+\(elapsed) s: done (\(Settings.finishBy))"
            : "t+\(elapsed) s of \(Int(Settings.resendAfter)) s"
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
