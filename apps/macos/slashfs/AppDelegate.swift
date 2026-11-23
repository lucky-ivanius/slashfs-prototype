import AppKit
import SlashfsKit
import UserNotifications

/// Owns the model, and gets the app through every way it can be asked to stop (SPEC §5.7):
///
/// - Quit from the menu, or a Quit Apple Event from another app: every Drive uploads what it
///   has left first, in the wait window, as ``MenuModel/quit()`` does.
/// - Logout, restart or shutdown: loginwindow sends the Quit Apple Event with that reason,
///   and the model answers it. While anything is not yet uploaded, the app replies
///   `terminateCancel`, which stops the request, and waits in the wait window with no time
///   limit. Once the model is done, the app quits, and loginwindow carries on with the
///   request it stopped. The app never sends it again. With nothing left to upload, the app
///   replies `terminateLater` and quits once every Drive is unmounted, by the 45 s deadline.
/// - A SIGTERM, which `launchctl bootout`, `sudo shutdown` and MDM send with no Apple Event
///   before it: it can't be stopped. The Drives get 45 s from it, and launchd kills the app
///   50 s after it. What they couldn't upload is on record for the next start to tell.
///
/// loginwindow asks a menu bar-only app to quit only after its point of no return, too late
/// to stop the request. So while anything is not yet uploaded, the app is a regular app,
/// with a Dock icon (ADR-0013).
///
/// Every one of these exits 0, so launchd doesn't start the app again.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    let model = MenuModel.forThisBuild()

    /// How long past the upload deadline the app waits for the Drives to let go of their
    /// Writer Leases before it exits anyway. launchd kills it 50 s after a SIGTERM.
    private static let exitGrace = Duration.seconds(3)

    private var sigterm: DispatchSourceSignal?
    /// Whether the model is done quitting, so the app may terminate.
    private var canTerminate = false
    /// Whether a logout, restart or shutdown began, by Apple Event or SIGTERM.
    private var isLoggingOut = false
    /// Whether AppKit waits for `reply(toApplicationShouldTerminate:)`.
    private var repliesLater = false
    /// Exits the app once the upload deadline and the grace after it have passed.
    private var exitWhenOverdue: DispatchWorkItem?

    func applicationWillFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
        // launchd's SIGTERM, from `launchctl bootout`, `sudo shutdown` or MDM, starts a quit by
        // the deadline, instead of killing the Drives' NFS servers on the spot.
        signal(SIGTERM, SIG_IGN)
        let source = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        source.setEventHandler { [weak self] in
            MainActor.assumeIsolated { self?.quitByTheDeadline() }
        }
        source.resume()
        sigterm = source
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        // `LSUIElement` starts the app as a menu bar app; from here the model decides.
        followDockIcon()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if canTerminate { return .terminateNow }
        if let request = Self.logoutRequest(in: NSAppleEventManager.shared().currentAppleEvent) {
            return answer(request)
        }
        // The wait window and the menu stay usable while the Drives upload, as they are
        // outside AppKit's terminateLater wait, so the app quits by itself once the model is
        // done. A script's Quit sees it cancelled, though the app then quits. During a
        // logout's wait, this Quit joins it and keeps its words.
        quitOnceDone()
        return .terminateCancel
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        // A click on the Dock icon, or Finder opening the running copy again: the wait window
        // or the setup window is what the user may be missing.
        if model.uploadWait != nil {
            model.showUploadWait()
        } else if model.onboarding != nil {
            model.showOnboarding()
        }
        return true
    }

    /// Replies to loginwindow's logout, restart or shutdown as the model answers it. Try
    /// Again in loginwindow's alert sends the request again, and lands here too.
    private func answer(_ request: LogoutRequest) -> NSApplication.TerminateReply {
        isLoggingOut = true
        switch model.answer(request) {
        case .stop:
            // No deadline: launchd sends no SIGTERM while the request is stopped.
            quitOnceDone()
            return .terminateCancel
        case .goOn:
            repliesLater = true
            exitOnceOverdue(after: MenuModel.quitDeadline)
            quitOnceDone()
            return .terminateLater
        }
    }

    /// Quits by the deadline, on a SIGTERM, joining any wait already running.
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

    /// Terminates once the model's Quit is over, joining it if it runs already.
    private func quitOnceDone() {
        Task {
            await model.quit()
            finish()
        }
    }

    /// Exits 0 once `budget` and the grace after it have passed from now, replacing an earlier
    /// exit, if the app hasn't quit by then. Letting go of the Writer Leases waits for a
    /// Coordinator that may not answer; the leases expire by themselves. Off the main queue,
    /// so a busy main thread can't hold it up, and `_exit`, so no exit handler races the
    /// Client's threads: it must be 0.
    private func exitOnceOverdue(after budget: Duration) {
        exitWhenOverdue?.cancel()
        let exit = DispatchWorkItem { _exit(0) }
        exitWhenOverdue = exit
        DispatchQueue.global().asyncAfter(
            deadline: .now() + (budget + Self.exitGrace).timeInterval, execute: exit)
    }

    /// Terminates once the model is done quitting.
    private func finish() {
        guard !canTerminate else { return }
        canTerminate = true
        // Nothing is left to upload, so a SIGTERM may end the app at once from here on.
        // Unregistering the job sends one to this very copy, and must not leave it waiting
        // 50 s for launchd's SIGKILL.
        sigterm?.cancel()
        signal(SIGTERM, SIG_DFL)
        // At logout, System Settings' daemon may not answer; a job the user turned off then
        // stops itself at the next login.
        if !isLoggingOut {
            model.stopLaunchingAtLoginIfTurnedOff()
        }
        if repliesLater {
            NSApplication.shared.reply(toApplicationShouldTerminate: true)
        } else {
            // After a stopped request, loginwindow carries on with it once the app has quit.
            NSApplication.shared.terminate(nil)
        }
    }

    /// Shows the Dock icon while the model needs it, and hides it once it doesn't. Switching
    /// leaves the app where it is: it doesn't come to the front.
    private func followDockIcon() {
        let needsDockIcon = withObservationTracking {
            model.needsDockIcon
        } onChange: {
            // The app delegate lives as long as the app.
            Task { @MainActor in self.followDockIcon() }
        }
        let policy: NSApplication.ActivationPolicy = needsDockIcon ? .regular : .accessory
        guard NSApplication.shared.activationPolicy() != policy else { return }
        NSApplication.shared.setActivationPolicy(policy)
    }

    /// The logout, restart or shutdown that `event` asks for, if it is loginwindow's Quit
    /// Apple Event for one.
    private static func logoutRequest(in event: NSAppleEventDescriptor?) -> LogoutRequest? {
        guard let reason = event?.attributeDescriptor(forKeyword: fourCharCode("why?"))?.enumCodeValue
        else { return nil }
        return LogoutRequest(reason: reason)
    }

    private static func fourCharCode(_ code: String) -> OSType {
        code.utf8.reduce(0) { $0 << 8 | OSType($1) }
    }

    // MARK: UNUserNotificationCenterDelegate

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        // Shown even while a window of the app is in front.
        [.banner, .list]
    }
}

/// Posts the model's notices as notifications. The app writes no log file, since messages
/// name Drives, so a notification is how it tells the user what they must know (SPEC §5.7).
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
