import SlashfsKit
import SwiftUI

/// Why the last sign-in failed, in plain words, with "Try Again".
struct SignInFailedView: View {
    let failure: SignInFailure
    let tryAgain: () -> Void

    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "exclamationmark.triangle")
                .font(.largeTitle)
                .foregroundStyle(.orange)
                .accessibilityHidden(true)
            Text(title)
                .font(.title2)
            explanation
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
        }
        Button("Try Again", action: tryAgain)
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .keyboardShortcut(.defaultAction)
    }

    private var title: LocalizedStringResource {
        switch failure {
        case .timedOut: "Sign-in timed out"
        case .other: "Sign-in didn't complete"
        }
    }

    private var explanation: Text {
        switch failure {
        case .timedOut:
            Text(
                """
                Nobody finished signing in in the browser within 5 minutes. If your account \
                isn't on the invite list, the sign-in page won't let you finish.
                """)
        case .other(let error):
            // The CLI's own message, shown as it is.
            Text(verbatim: error.localizedDescription)
        }
    }
}
