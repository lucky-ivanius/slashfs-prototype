import SlashfsKit
import SwiftUI

/// Why a Drive couldn't be made, in plain words.
struct MakeDriveFailureText: View {
    let failure: MakeDriveFailure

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
        case .invalidName(let reason):
            // The CLI's own message, which says what is wrong with the name.
            Text(verbatim: reason)
        case .nameTaken(let name):
            Text("You already have a Drive named “\(name)”. Choose another name.")
        case .notSignedIn:
            Text("This Mac isn't signed in any more. Sign in again from the slashfs menu.")
        case .noMasterKey:
            Text(
                """
                Your account already has Drives, and this Mac can't open them yet. Enter your \
                Recovery Phrase first.
                """)
        case .other(let error):
            // The CLI's own message, shown as it is.
            Text(verbatim: error.localizedDescription)
        }
    }
}
