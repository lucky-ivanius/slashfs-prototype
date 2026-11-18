import SlashfsKit
import SwiftUI

/// Recovery: the user types their 24 words, or pastes the whole phrase, and `slashfs recover`
/// puts the Master Key back on this Mac. A refused word is outlined, and the rest stay as
/// they were typed.
struct RecoveryView: View {
    @Bindable var model: AppModel
    let back: () -> Void
    /// Called once the Master Key is on this Mac.
    let recovered: () -> Void

    /// Whether a recovery is running. Setting it starts `slashfs recover`. Closing the
    /// window cancels the task, which stops the CLI.
    @State private var isRecovering = false
    @FocusState private var focusedWord: Int?

    private static let wordsPerRow = 3

    var body: some View {
        VStack(spacing: 16) {
            Text("Enter Your Recovery Phrase")
                .font(.title2)
            Text("Type its 24 words in order, or paste the whole phrase into the first field.")
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
            Grid(horizontalSpacing: 10, verticalSpacing: 8) {
                // There are always 24 fields, so places identify them.
                ForEach(rows, id: \.self) { row in
                    GridRow {
                        ForEach(row, id: \.self) { place in
                            RecoveryWordField(
                                number: place + 1, word: $model.recoveryEntry[place],
                                isRefused: model.recoveryEntry.refusedWord == place
                            )
                            .focused($focusedWord, equals: place)
                            .onSubmit(focusNextWord)
                        }
                    }
                }
            }
            if case .failed(let failure) = model.recovery {
                RecoveryFailureText(failure: failure)
            }
            HStack(spacing: 8) {
                Button("Back", action: back)
                Spacer()
                if isRecovering {
                    ProgressView()
                        .controlSize(.small)
                }
                Button("Recover", action: startRecovery)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.large)
                    .keyboardShortcut(.defaultAction)
                    .disabled(model.recoveryEntry.isComplete == false)
            }
        }
        .disabled(isRecovering)
        .onAppear(perform: focusFirstWord)
        .onDisappear(perform: model.forgetRecoveryEntry)
        .onChange(of: model.recoveryEntry.refusedWord) { _, refused in
            focusRefusedWord(refused)
        }
        .task(id: isRecovering) {
            await recoverIfStarted()
        }
    }

    /// The places of the fields, a row at a time.
    private var rows: [Range<Int>] {
        let count = RecoveryPhrase.wordCount
        return stride(from: 0, to: count, by: Self.wordsPerRow).map { start in
            start..<min(start + Self.wordsPerRow, count)
        }
    }

    private func focusFirstWord() {
        focusedWord = 0
    }

    private func focusNextWord() {
        guard let focusedWord, focusedWord + 1 < RecoveryPhrase.wordCount else {
            startRecovery()
            return
        }
        self.focusedWord = focusedWord + 1
    }

    private func focusRefusedWord(_ refused: Int?) {
        if let refused {
            focusedWord = refused
        }
    }

    private func startRecovery() {
        guard model.recoveryEntry.isComplete else { return }
        isRecovering = true
    }

    private func recoverIfStarted() async {
        guard isRecovering else { return }
        await model.recover()
        // A cancelled recovery's window has closed.
        guard Task.isCancelled == false else { return }
        isRecovering = false
        if model.recovery == .recovered {
            recovered()
        }
    }
}
