import SwiftUI

/// The end of onboarding for now: this Mac is signed in.
struct SignedInView: View {
    let close: () -> Void

    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "checkmark.circle.fill")
                .font(.largeTitle)
                .foregroundStyle(.green)
                .accessibilityHidden(true)
            Text("Signed in")
                .font(.title)
            Text(
                "This Mac is signed in to slashfs. Allow its notifications, so slashfs can tell you if saved changes ever fail to reach 0G."
            )
            .multilineTextAlignment(.center)
            .foregroundStyle(.secondary)
        }
        Button("Close", action: close)
            .controlSize(.large)
            .keyboardShortcut(.defaultAction)
    }
}
