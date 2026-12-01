import CoreServices
import Foundation

public enum LogoutRequest: Equatable, Sendable {
    case logOut
    case restart
    case shutDown

    public init?(reason: OSType) {
        switch reason {
        case OSType(kAELogOut), OSType(kAEReallyLogOut): self = .logOut
        case OSType(kAEShowRestartDialog), OSType(kAERestart): self = .restart
        case OSType(kAEShowShutdownDialog), OSType(kAEShutDown): self = .shutDown
        default: return nil
        }
    }
}

public enum LogoutAnswer: Equatable, Sendable {
    case stop
    case goOn
}

extension MenuModel {
    /// Stops the request while anything is not yet uploaded, and starts quitting either way.
    /// Returns at once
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

    /// loginwindow asks a menu bar-only app too late to stop a logout, so the app shows a Dock
    /// icon while anything is not yet uploaded
    public var needsDockIcon: Bool {
        showsBadge
    }
}
