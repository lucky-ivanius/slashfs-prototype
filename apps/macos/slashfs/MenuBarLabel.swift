import AppKit
import SlashfsKit
import SwiftUI

/// The menu bar item's icon. It is drawn at launch, so it also reads whether this Mac is
/// signed in, and opens onboarding if it isn't.
struct MenuBarLabel: View {
    let model: AppModel

    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Label("slashfs", systemImage: "externaldrive")
            .labelStyle(.iconOnly)
            .task {
                await openOnboardingIfSignedOut()
            }
    }

    private func openOnboardingIfSignedOut() async {
        await model.readSignIn()
        guard model.signIn == .signedOut else { return }
        openWindow(id: WindowID.onboarding)
        NSApplication.shared.activate()
    }
}
