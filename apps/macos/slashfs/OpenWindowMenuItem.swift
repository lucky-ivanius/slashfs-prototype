import AppKit
import SwiftUI

/// A menu item that opens one of the App's windows and brings the App to the front, such as
/// "Sign In…", which opens onboarding.
struct OpenWindowMenuItem: View {
    let title: LocalizedStringKey
    let windowID: String

    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Button(title, action: open)
    }

    private func open() {
        openWindow(id: windowID)
        NSApplication.shared.activate()
    }
}
