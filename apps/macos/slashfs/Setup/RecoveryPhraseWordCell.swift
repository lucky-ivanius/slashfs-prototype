import SwiftUI

/// One numbered word of the Recovery Phrase in its grid.
struct RecoveryPhraseWordCell: View {
    let number: Int
    let word: String

    var body: some View {
        HStack(spacing: 6) {
            Text(number, format: .number)
                .monospacedDigit()
                .foregroundStyle(.secondary)
                .frame(minWidth: 20, alignment: .trailing)
            Text(verbatim: word)
                .font(.body.monospaced())
        }
        .accessibilityElement(children: .combine)
    }
}
