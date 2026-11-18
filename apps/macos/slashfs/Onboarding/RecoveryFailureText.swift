import SlashfsKit
import SwiftUI

/// Why the Recovery Phrase didn't put the Master Key back, in plain words.
struct RecoveryFailureText: View {
    let failure: RecoveryFailure

    var body: some View {
        Label {
            message
                .fixedSize(horizontal: false, vertical: true)
        } icon: {
            Image(systemName: "exclamationmark.triangle")
        }
        .foregroundStyle(.red)
    }

    private var message: Text {
        switch failure {
        case .unknownWord(let place):
            Text("Word \(place) isn't a Recovery Phrase word. Check its spelling.")
        case .invalidPhrase:
            Text(
                "These words don't fit together. One of them is mistyped, or in the wrong place.")
        case .wrongPhrase:
            Text(
                """
                This Recovery Phrase doesn't open your Drives. Check that it's the one for this \
                account.
                """)
        case .nothingToRecover:
            Text(
                """
                Your account has no Drives yet, so there's nothing to recover. Go back and set \
                up slashfs instead.
                """)
        case .notSignedIn:
            Text("This Mac isn't signed in any more. Sign in again from the slashfs menu.")
        case .other(let error):
            // The CLI's own message, shown as it is.
            Text(verbatim: error.localizedDescription)
        }
    }
}
