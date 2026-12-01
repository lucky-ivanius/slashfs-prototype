import AppKit
import SlashfsKit
import UserNotifications

/// Gets the app through Quit, logout and SIGTERM, uploading first. Every stop exits 0, so
/// launchd doesn't start the app again
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    let model = MenuModel.forThisBuild()

    private static let exitGrace = Duration.seconds(3)

    private var sigterm: DispatchSourceSignal?
    private var canTerminate = false
    private var isLoggingOut = false
    private var repliesLater = false
    private var overdueExit: DispatchWorkItem?

    func applicationWillFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
        signal(SIGTERM, SIG_IGN)
        let source = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        source.setEventHandler { [weak self] in
            MainActor.assumeIsolated { self?.quitByTheDeadline() }
        }
        source.resume()
        sigterm = source
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        followDockIcon()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if canTerminate { return .terminateNow }
        if let request = Self.logoutRequest(in: NSAppleEventManager.shared().currentAppleEvent) {
            return answer(request)
        }
        quitOnceDone()
        return .terminateCancel
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        if model.uploadWait != nil {
            model.showUploadWait()
        } else if model.onboarding != nil {
            model.showOnboarding()
        }
        return true
    }

    private func answer(_ request: LogoutRequest) -> NSApplication.TerminateReply {
        isLoggingOut = true
        switch model.answer(request) {
        case .stop:
            quitOnceDone()
            return .terminateCancel
        case .goOn:
            repliesLater = true
            exitOnceOverdue(after: MenuModel.quitDeadline)
            quitOnceDone()
            return .terminateLater
        }
    }

    private func quitByTheDeadline() {
        guard !canTerminate else { return }
        isLoggingOut = true
        let budget = MenuModel.quitDeadline
        exitOnceOverdue(after: budget)
        Task {
            await model.quit(within: budget)
            finish()
        }
    }

    private func quitOnceDone() {
        Task {
            await model.quit()
            finish()
        }
    }

    /// Exits 0 with `_exit` off the main queue once `budget` and `exitGrace` pass, so a busy
    /// main thread or an exit handler can't hold it up
    private func exitOnceOverdue(after budget: Duration) {
        overdueExit?.cancel()
        let exit = DispatchWorkItem { _exit(0) }
        overdueExit = exit
        DispatchQueue.global().asyncAfter(
            deadline: .now() + (budget + Self.exitGrace).timeInterval, execute: exit)
    }

    private func finish() {
        guard !canTerminate else { return }
        canTerminate = true
        sigterm?.cancel()
        signal(SIGTERM, SIG_DFL)
        if !isLoggingOut {
            model.stopLaunchingAtLoginIfTurnedOff()
        }
        if repliesLater {
            NSApplication.shared.reply(toApplicationShouldTerminate: true)
        } else {
            NSApplication.shared.terminate(nil)
        }
    }

    private func followDockIcon() {
        let needsDockIcon = withObservationTracking {
            model.needsDockIcon
        } onChange: {
            Task { @MainActor in self.followDockIcon() }
        }
        let policy: NSApplication.ActivationPolicy = needsDockIcon ? .regular : .accessory
        guard NSApplication.shared.activationPolicy() != policy else { return }
        NSApplication.shared.setActivationPolicy(policy)
    }

    private static func logoutRequest(in event: NSAppleEventDescriptor?) -> LogoutRequest? {
        guard let reason = event?.attributeDescriptor(forKeyword: fourCharCode("why?"))?.enumCodeValue
        else { return nil }
        return LogoutRequest(reason: reason)
    }

    private static func fourCharCode(_ code: String) -> OSType {
        code.utf8.reduce(0) { $0 << 8 | OSType($1) }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list]
    }
}

enum Notifications {
    @MainActor
    static func post(_ notice: Notice) {
        Task {
            let center = UNUserNotificationCenter.current()
            guard (try? await center.requestAuthorization(options: [.alert])) == true else { return }
            let content = UNMutableNotificationContent()
            content.title = notice.title
            content.body = notice.body
            try? await center.add(UNNotificationRequest(identifier: notice.id, content: content, trigger: nil))
        }
    }
}
