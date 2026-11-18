import SlashfsKit
import SwiftUI

/// The second step of the Recovery Phrase sheet: the user types back 3 of its words, chosen
/// at random, to show they wrote it down. A wrong word sends them back to look again.
struct RecoveryPhraseCheckView: View {
    let phrase: RecoveryPhrase
    let passed: () -> Void
    let lookAgain: () -> Void

    @State private var answers = Array(repeating: "", count: RecoveryPhrase.checkedWordCount)
    @State private var isWrong = false
    @FocusState private var focusedAnswer: Int?

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("Check Your Recovery Phrase")
                .font(.title2)
            Text("Type these words from the phrase you wrote down.")
                .foregroundStyle(.secondary)
            Form {
                ForEach(answers.indices, id: \.self) { answer in
                    TextField(
                        "Word \(phrase.checkedWords[answer] + 1)", text: $answers[answer]
                    )
                    .autocorrectionDisabled()
                    .focused($focusedAnswer, equals: answer)
                    .onSubmit(nextAnswer)
                }
            }
            if isWrong {
                Label(
                    "That doesn't match your Recovery Phrase. Look at it again, and check what you wrote down.",
                    systemImage: "exclamationmark.triangle"
                )
                .foregroundStyle(.red)
                .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Button("Look Again", action: lookAgain)
                Spacer()
                Button("Continue", action: check)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.large)
                    .keyboardShortcut(.defaultAction)
                    .disabled(answers.contains(where: \.isEmpty))
            }
        }
        .onAppear(perform: focusFirstAnswer)
        .onChange(of: answers) {
            isWrong = false
        }
    }

    private func focusFirstAnswer() {
        focusedAnswer = 0
    }

    private func nextAnswer() {
        guard let focusedAnswer, focusedAnswer + 1 < answers.count else {
            check()
            return
        }
        self.focusedAnswer = focusedAnswer + 1
    }

    private func check() {
        guard answers.contains(where: \.isEmpty) == false else { return }
        if phrase.isWrittenDown(answers: answers) {
            passed()
        } else {
            isWrong = true
        }
    }
}
