import AppKit
import SwiftUI

/// "Sign In…" in the menu, for a Mac that isn't signed in: it opens onboarding.
struct SignInMenuItem: View {
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Button("Sign In…", action: openOnboarding)
    }

    private func openOnboarding() {
        openWindow(id: WindowID.onboarding)
        NSApplication.shared.activate()
    }
}
