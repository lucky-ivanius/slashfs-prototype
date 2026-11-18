import SwiftUI

/// The first step of the Recovery Phrase sheet: the phrase, and what to do with it.
struct RecoveryPhraseShownView: View {
    let words: [String]
    let writtenDown: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Your Recovery Phrase")
                .font(.title2)
            Text(
                """
                Write these 24 words down, in order, and keep them somewhere safe. They're the \
                only way to open your Drives on another Mac, or on this one if it loses your \
                Master Key. slashfs won't show them again.
                """
            )
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
            RecoveryPhraseGrid(words: words)
            HStack {
                Spacer()
                Button("I've Written It Down", action: writtenDown)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.large)
                    .keyboardShortcut(.defaultAction)
            }
        }
    }
}
