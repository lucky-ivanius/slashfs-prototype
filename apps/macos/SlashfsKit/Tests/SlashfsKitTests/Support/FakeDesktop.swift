import Foundation

@testable import SlashfsKit

/// Records what the state model asks of macOS, instead of doing it.
@MainActor
final class FakeDesktop {
    /// The URLs opened in the browser, in order.
    private(set) var openedURLs: [URL] = []
    /// How many times the App was brought to the front.
    private(set) var timesBroughtToFront = 0
    /// How many times the user was asked to allow notifications.
    private(set) var timesAskedToAllowNotifications = 0

    var desktop: Desktop {
        Desktop(
            openInBrowser: { self.openedURLs.append($0) },
            bringAppToFront: { self.timesBroughtToFront += 1 },
            askToAllowNotifications: { self.timesAskedToAllowNotifications += 1 })
    }
}
