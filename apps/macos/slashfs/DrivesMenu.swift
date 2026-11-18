import AppKit
import SlashfsKit
import SwiftUI

/// The menu bar item's window: every Drive the user owns, with the mounted ones' status.
struct DrivesMenu: View {
    let model: AppModel

    /// How many times the window has opened. Each opening lists the Drives again.
    @State private var openings = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            DriveListView(drives: model.drives, status: model.status)
            Divider()
            if model.offersSignIn {
                OpenWindowMenuItem(title: "Sign In…", windowID: WindowID.onboarding)
            }
            if case .read = model.drives {
                OpenWindowMenuItem(title: "New Drive…", windowID: WindowID.newDrive)
            }
            Button("Quit slashfs", action: quit)
                .keyboardShortcut("q")
        }
        .padding(12)
        .frame(width: 300, alignment: .leading)
        .background(MenuWindowObserver(isOpenChanged: menuOpenedOrClosed))
        .task(id: openings) {
            await model.readDrives()
        }
    }

    /// The status is watched live while the menu is open.
    private func menuOpenedOrClosed(_ isOpen: Bool) {
        if isOpen {
            openings += 1
            model.surfaceAppeared(WindowID.menu)
        } else {
            model.surfaceDisappeared(WindowID.menu)
        }
    }

    private func quit() {
        NSApplication.shared.terminate(nil)
    }
}
