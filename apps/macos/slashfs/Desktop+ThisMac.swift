import AppKit
import SlashfsKit

extension Desktop {
    /// The real actions: the default browser through NSWorkspace, and AppKit activation.
    static var thisMac: Desktop {
        Desktop(
            openInBrowser: { url in
                // A Mac with no browser to open it shows its own alert.
                _ = NSWorkspace.shared.open(url)
            },
            bringAppToFront: {
                NSApplication.shared.activate()
                // A menu bar App isn't always let in front of the browser the user was in,
                // so raise its windows as well.
                for window in NSApplication.shared.windows
                where window.isVisible && window.canBecomeMain {
                    window.orderFrontRegardless()
                }
            })
    }
}
