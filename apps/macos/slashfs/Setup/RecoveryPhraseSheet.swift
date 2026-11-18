import SlashfsKit
import SwiftUI

/// The sheet that shows the Recovery Phrase of a Master Key just made, once, and then checks
/// that the user wrote it down. It can't be dismissed until they have.
struct RecoveryPhraseSheet: View {
    let phrase: RecoveryPhrase
    /// Called once the user has typed back the words asked for.
    let writtenDown: () -> Void

    @State private var isChecking = false

    var body: some View {
        VStack {
            if isChecking {
                RecoveryPhraseCheckView(phrase: phrase, passed: writtenDown, lookAgain: showPhrase)
            } else {
                RecoveryPhraseShownView(words: phrase.words, writtenDown: startCheck)
            }
        }
        .padding(28)
        .frame(width: 540)
        .interactiveDismissDisabled()
    }

    private func startCheck() {
        isChecking = true
    }

    private func showPhrase() {
        isChecking = false
    }
}
