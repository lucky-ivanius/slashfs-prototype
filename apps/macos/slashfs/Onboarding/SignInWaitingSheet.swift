import SlashfsKit
import SwiftUI

/// The sheet shown while the CLI waits for the user to finish signing in in the browser.
struct SignInWaitingSheet: View {
    let signIn: SignInState
    let cancel: () -> Void

    var body: some View {
        VStack(spacing: 16) {
            ProgressView()
                .controlSize(.large)
            if signIn == .waitingForBrowser {
                Text("Finish signing in in your browser…")
                    .font(.headline)
                Text("slashfs stops waiting after 5 minutes.")
                    .foregroundStyle(.secondary)
            } else {
                Text("Opening your browser…")
                    .font(.headline)
            }
            Button("Cancel", role: .cancel, action: cancel)
                .keyboardShortcut(.cancelAction)
        }
        .padding(32)
        .frame(minWidth: 340)
    }
}
