import AppKit
import SlashfsKit
import SwiftUI

/// The menu bar menu: the model's items, then Settings and Quit. It is a native menu, so
/// labels show as disabled items and keyboard and VoiceOver users get the menu they know.
struct MenuContent: View {
    let model: MenuModel

    @Environment(\.openWindow) private var openWindow
    @Environment(\.openSettings) private var openSettings

    var body: some View {
        MenuEntries(entries: model.menu, perform: perform)
        Divider()
        Button("Settings…") {
            openSettings()
            // A menu bar app isn't active, so its window would open behind the others.
            NSApplication.shared.activate()
        }
        .keyboardShortcut(",")
        Button("Quit slashfs") {
            // The app delegate has every Drive upload what it has left first, in the wait
            // window, as for a Quit from anywhere else.
            NSApplication.shared.terminate(nil)
        }
        .keyboardShortcut("q")
        .disabled(model.isQuitting)
    }

    private func perform(_ action: MenuAction) {
        switch action {
        case .signIn:
            Task { await model.startSignIn() }
        case .cancelSignIn:
            model.cancelSignIn()
        case .signOut:
            Task { await model.signOut() }
        case .openInFinder(let id):
            model.openInFinder(id)
        case .setMounted(let id, let on):
            Task { await model.setMounted(id, on) }
        case .newDrive:
            openWindow.inFront(id: NewDriveView.windowID)
        case .showOnboarding:
            model.showOnboarding()
        case .showUploadWait:
            model.showUploadWait()
        case .showRecoveryKey:
            Task { await model.showRecoveryKey() }
        case .showAgents:
            openWindow.inFront(id: AgentsView.windowID)
        case .newWorkspace:
            openWindow.inFront(id: NewWorkspaceView.windowID)
        case .inviteMember:
            openWindow.inFront(id: InviteMemberView.windowID)
        case .acceptInvitation(let id):
            Task { await model.acceptInvitation(id) }
        case .declineInvitation(let id):
            Task { await model.declineInvitation(id) }
        }
    }
}

/// Menu items for `entries`, submenus included.
private struct MenuEntries: View {
    let entries: [MenuEntry]
    let perform: (MenuAction) -> Void

    var body: some View {
        ForEach(Array(entries.enumerated()), id: \.offset) { _, entry in
            switch entry {
            case .label(let text):
                Text(verbatim: text)
            case .button(let title, let action):
                Button(title) { perform(action) }
            case .toggle(let title, let isOn, let action):
                Toggle(
                    title,
                    isOn: Binding(
                        get: { isOn },
                        set: { _ in action.map(perform) })
                )
                .disabled(action == nil)
            case .submenu(let title, let subtitle, let entries):
                Menu {
                    // A submenu holds the same kinds of entries, so the view nests itself.
                    AnyView(MenuEntries(entries: entries, perform: perform))
                } label: {
                    Text(verbatim: title)
                    Text(verbatim: subtitle)
                }
            case .divider:
                Divider()
            }
        }
    }
}
