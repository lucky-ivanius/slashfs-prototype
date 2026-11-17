import SwiftUI

/// The first step of onboarding: what signing in is for, and "Sign in".
struct SignInPrompt: View {
    let signIn: () -> Void

    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "externaldrive.badge.person.crop")
                .font(.largeTitle)
                .foregroundStyle(.tint)
                .accessibilityHidden(true)
            Text("Welcome to slashfs")
                .font(.title)
            Text(
                "Sign in with your invited account. You finish signing in in your default browser."
            )
            .multilineTextAlignment(.center)
            .foregroundStyle(.secondary)
        }
        Button("Sign In", action: signIn)
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .keyboardShortcut(.defaultAction)
    }
}
