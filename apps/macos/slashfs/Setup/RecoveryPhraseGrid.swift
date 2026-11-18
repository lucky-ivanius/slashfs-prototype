import SwiftUI

/// The Recovery Phrase as a numbered grid, 4 words to a row, as `slashfs init` prints it.
/// Its words can't be selected, and there is no Copy button, so the phrase never reaches the
/// clipboard, Universal Clipboard or a clipboard manager.
struct RecoveryPhraseGrid: View {
    let words: [String]

    private static let wordsPerRow = 4

    var body: some View {
        Grid(alignment: .leading, horizontalSpacing: 24, verticalSpacing: 10) {
            // The phrase never changes while it is shown, so places identify its words.
            ForEach(rows, id: \.self) { row in
                GridRow {
                    ForEach(row, id: \.self) { place in
                        RecoveryPhraseWordCell(number: place + 1, word: words[place])
                    }
                }
            }
        }
        .textSelection(.disabled)
        .privacySensitive()
        .padding(16)
        .frame(maxWidth: .infinity)
        .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 8))
    }

    /// The places of the words, a row at a time.
    private var rows: [Range<Int>] {
        stride(from: 0, to: words.count, by: Self.wordsPerRow).map { start in
            start..<min(start + Self.wordsPerRow, words.count)
        }
    }
}
