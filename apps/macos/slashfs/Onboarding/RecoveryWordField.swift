import SwiftUI

/// One of recovery's 24 numbered fields, outlined in red while the CLI has refused its word.
struct RecoveryWordField: View {
    let number: Int
    @Binding var word: String
    let isRefused: Bool

    var body: some View {
        HStack(spacing: 6) {
            Text(number, format: .number)
                .monospacedDigit()
                .foregroundStyle(.secondary)
                .frame(minWidth: 20, alignment: .trailing)
                .accessibilityHidden(true)
            TextField("Word \(number)", text: $word, prompt: Text(verbatim: ""))
                .labelsHidden()
                .textFieldStyle(.roundedBorder)
                .autocorrectionDisabled()
                .overlay {
                    if isRefused {
                        RoundedRectangle(cornerRadius: 5)
                            .stroke(.red, lineWidth: 2)
                    }
                }
                .accessibilityValue(isRefused ? Text("Not a Recovery Phrase word") : Text(verbatim: ""))
        }
    }
}
