import Foundation

/// What the state model asks of macOS on the user's behalf. The App target does it with
/// AppKit; tests record it instead.
public struct Desktop: Sendable {
    /// Opens a web page in the user's default browser.
    let openInBrowser: @MainActor @Sendable (URL) -> Void
    /// Brings the App, and its open window, to the front.
    let bringAppToFront: @MainActor @Sendable () -> Void

    public init(
        openInBrowser: @escaping @MainActor @Sendable (URL) -> Void,
        bringAppToFront: @escaping @MainActor @Sendable () -> Void
    ) {
        self.openInBrowser = openInBrowser
        self.bringAppToFront = bringAppToFront
    }
}
