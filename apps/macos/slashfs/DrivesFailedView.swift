import SlashfsKit
import SwiftUI

/// Why the user's Drives couldn't be listed, in plain words.
struct DrivesFailedView: View {
    let failure: DrivesFailure

    var body: some View {
        switch failure {
        case .notSignedIn:
            Label("Sign in to see your Drives.", systemImage: "person.crop.circle.badge.exclamationmark")
                .foregroundStyle(.secondary)
        case .noMasterKey:
            VStack(alignment: .leading, spacing: 4) {
                Label("This Mac can't open your Drives yet", systemImage: "key")
                Text("Enter your Recovery Phrase to open them here.")
                    .foregroundStyle(.secondary)
                OpenWindowMenuItem(title: "Enter Recovery Phrase…", windowID: WindowID.onboarding)
            }
        case .other(let error):
            // The CLI's own message, shown as it is.
            Label(error.localizedDescription, systemImage: "exclamationmark.triangle")
                .foregroundStyle(.red)
        }
    }
}
