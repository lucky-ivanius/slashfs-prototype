import CoreServices
import Foundation

/// A logout, restart or shutdown, as loginwindow asks for it with a Quit Apple Event
/// (SPEC §5.7).
public enum LogoutRequest: Equatable, Sendable {
    /// The Mac logs out: `logo` or `rlgo`.
    case logOut
    /// The Mac restarts: `rrst` or `rest`.
    case restart
    /// The Mac shuts down: `rsdn` or `shut`.
    case shutDown

    /// The request a Quit Apple Event's reason (its `why?` attribute) stands for, or `nil`
    /// for a Quit that is no logout, restart or shutdown.
    public init?(reason: OSType) {
        switch reason {
        case OSType(kAELogOut), OSType(kAEReallyLogOut): self = .logOut
        case OSType(kAEShowRestartDialog), OSType(kAERestart): self = .restart
        case OSType(kAEShowShutdownDialog), OSType(kAEShutDown): self = .shutDown
        default: return nil
        }
    }
}

/// Whether the app stops a logout, restart or shutdown, as it answers loginwindow.
public enum LogoutAnswer: Equatable, Sendable {
    /// The app stops the request until every Drive has uploaded what it had left. loginwindow
    /// carries on with it by itself once the app quits.
    case stop
    /// The request goes on, once the app has quit.
    case goOn
}

extension MenuModel {
    /// Answers a logout, restart or shutdown, and starts quitting. While anything is not yet
    /// uploaded the app must stop the request: every Drive unmounts and the wait window shows,
    /// with no time limit. Otherwise the request goes on, and the Drives get
    /// ``quitDeadline`` to upload whatever their unmounting hands them. It returns at once;
    /// ``quit()`` returns once the app may quit.
    public func answer(_ request: LogoutRequest) -> LogoutAnswer {
        let reason = LeaveReason(request)
        if showsBadge {
            _ = quitting(reason)
            return .stop
        }
        client?.giveUpPendingAfter(within: Self.quitDeadline.timeInterval)
        _ = quitting(reason)
        return .goOn
    }

    /// Whether the app shows a Dock icon: while anything is not yet uploaded, as the menu bar
    /// icon's badge does. Only a regular app, with a Dock icon, is asked by loginwindow in
    /// time to stop a logout; a menu bar-only app is asked after the point of no return
    /// (ADR-0013).
    public var needsDockIcon: Bool {
        showsBadge
    }
}
