import SlashfsKit
import SwiftUI

/// Shows ``RecoveryPhraseSheet`` while the state model holds a Recovery Phrase, and makes the
/// model drop it however the sheet closes: once it is written down, or with its window.
struct RecoveryPhraseSheetModifier: ViewModifier {
    let model: AppModel

    @State private var isShown = false

    func body(content: Content) -> some View {
        content
            .sheet(isPresented: $isShown, onDismiss: forget) {
                if let phrase = model.recoveryPhrase {
                    RecoveryPhraseSheet(phrase: phrase, writtenDown: forget)
                        .onDisappear(perform: forget)
                }
            }
            .onChange(of: model.recoveryPhrase == nil, initial: true) { _, isForgotten in
                isShown = isForgotten == false
            }
    }

    private func forget() {
        model.forgetRecoveryPhrase()
    }
}

extension View {
    /// Shows the Recovery Phrase sheet over this view while `model` holds a Recovery Phrase.
    func recoveryPhraseSheet(model: AppModel) -> some View {
        modifier(RecoveryPhraseSheetModifier(model: model))
    }
}
