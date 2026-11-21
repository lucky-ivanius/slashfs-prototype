import AppKit
import SlashfsKit
import UserNotifications

/// Owns the model, and gets the app through every way it can be asked to stop (SPEC §5.7):
///
/// - Quit from the menu, or a Quit Apple Event from another app: every Drive uploads what it
///   has left first, in the wait window, as ``MenuModel/quit()`` does.
/// - Logout, restart or shut down: loginwindow sends the Quit Apple Event with that reason,
///   then launchd sends SIGTERM 2–3 s later and SIGKILL 50 s after that. The app replies
///   `terminateLater`, treats the SIGTERM as the same request, and gives the Drives 45 s from
///   the first of them to upload, without asking the user anything.
///
/// Every one of these exits 0, so launchd doesn't start the app again.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    let model = MenuModel.forThisBuild()

    /// How long past the upload deadline the app waits for the Drives to let go of their
    /// Writer Leases before it exits anyway. launchd kills it about 52 s after the Quit Apple
    /// Event of a logout.
    private static let exitGrace = Duration.seconds(3)

    private var sigterm: DispatchSourceSignal?
    /// Whether the model is done quitting, so the app may terminate.
    private var canTerminate = false
    /// Whether a logout, restart or shut down began, by Apple Event or SIGTERM.
    private var isLoggingOut = false
    /// Whether AppKit waits for `reply(toApplicationShouldTerminate:)`.
    private var repliesLater = false

    func applicationWillFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
        // launchd's SIGTERM, at logout or when the job is stopped, starts the same quit as
        // the Apple Event, instead of killing the Drives' NFS servers on the spot.
        signal(SIGTERM, SIG_IGN)
        let source = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        source.setEventHandler { [weak self] in
            MainActor.assumeIsolated { self?.logOut(replyingLater: false) }
        }
        source.resume()
        sigterm = source
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if canTerminate { return .terminateNow }
        if Self.isLogoutQuit(NSAppleEventManager.shared().currentAppleEvent) {
            logOut(replyingLater: true)
            return .terminateLater
        }
        guard !isLoggingOut else { return .terminateCancel }
        // The wait window may need the user, which AppKit's terminateLater run loop mode
        // doesn't serve well, so the app quits by itself once the model is done.
        Task {
            await model.quit()
            finish()
        }
        return .terminateCancel
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        // Finder opens the running copy again; the setup window is what it may be missing.
        if model.onboarding != nil {
            model.showOnboarding()
        }
        return true
    }

    /// Starts quitting for a logout, restart or shut down, once.
    private func logOut(replyingLater: Bool) {
        repliesLater = repliesLater || replyingLater
        guard !isLoggingOut, !canTerminate else { return }
        isLoggingOut = true
        let budget = MenuModel.logoutUploadTime
        Task {
            await model.quitForLogout(within: budget)
            finish()
        }
        // Letting go of the Writer Leases waits for a Coordinator that may not answer; the
        // leases expire by themselves. A main-queue timer wouldn't fire while AppKit waits
        // for the reply.
        DispatchQueue.global().asyncAfter(deadline: .now() + (budget + Self.exitGrace).timeInterval) {
            exit(0)
        }
    }

    /// Terminates once the model is done quitting.
    private func finish() {
        guard !canTerminate else { return }
        canTerminate = true
        // At logout, System Settings' daemon may not answer; a job the user turned off then
        // stops itself at the next login.
        if !isLoggingOut {
            model.stopLaunchingAtLoginIfTurnedOff()
        }
        if repliesLater {
            NSApplication.shared.reply(toApplicationShouldTerminate: true)
        } else {
            NSApplication.shared.terminate(nil)
        }
    }

    /// Whether `event` is the Quit Apple Event loginwindow sends at logout, restart or shut
    /// down.
    private static func isLogoutQuit(_ event: NSAppleEventDescriptor?) -> Bool {
        guard let reason = event?.attributeDescriptor(forKeyword: fourCharCode("why?"))?.enumCodeValue
        else { return false }
        // kAELogOut, kAEReallyLogOut, kAEShowRestartDialog, kAERestart, kAEShowShutdownDialog,
        // kAEShutDown.
        return ["logo", "rlgo", "rrst", "rest", "rsdn", "shut"].map(fourCharCode).contains(reason)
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
