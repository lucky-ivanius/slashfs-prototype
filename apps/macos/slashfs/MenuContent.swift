import AppKit
import SlashfsKit
import SwiftUI

/// The menu bar menu: the model's items, then Quit. It is a native menu, so labels show as
/// disabled items and keyboard and VoiceOver users get the menu they know.
struct MenuContent: View {
    let model: MenuModel

    var body: some View {
        ForEach(Array(model.menu.enumerated()), id: \.offset) { _, entry in
            switch entry {
            case .label(let text):
                Text(verbatim: text)
            case .button(let title, let action):
                Button(title) { perform(action) }
            }
        }
        Divider()
        Button("Quit slashfs") {
            NSApplication.shared.terminate(nil)
        }
        .keyboardShortcut("q")
    }

    private func perform(_ action: MenuAction) {
        switch action {
        case .signIn:
            Task { await model.startSignIn() }
        case .cancelSignIn:
            model.cancelSignIn()
        case .signOut:
            Task { await model.signOut() }
        }
    }
}
