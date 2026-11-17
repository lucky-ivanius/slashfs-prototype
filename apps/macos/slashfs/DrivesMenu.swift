import AppKit
import SlashfsKit
import SwiftUI

/// The menu bar item's window: the Drives mounted on this Mac.
struct DrivesMenu: View {
    let model: AppModel

    /// How many times the window has opened. Each opening reads the status again.
    @State private var openings = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            StatusView(status: model.status)
            Divider()
            if model.signIn.needsSignIn {
                SignInMenuItem()
            }
            Button("Quit slashfs", action: quit)
                .keyboardShortcut("q")
        }
        .padding(12)
        .frame(width: 280, alignment: .leading)
        .task(id: openings) {
            await model.readStatus()
        }
        // The window becomes key each time the menu opens.
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.didBecomeKeyNotification)) {
            _ in
            openings += 1
        }
    }

    private func quit() {
        NSApplication.shared.terminate(nil)
    }
}
