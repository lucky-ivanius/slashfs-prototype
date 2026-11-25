import AppKit
import SlashfsKit
import SwiftUI

/// The window "Show Recovery Key" opens, once the Mac's owner has confirmed: the 24 words and
/// the code, which both stand for the Master Key, each with Copy (SPEC §5.8, ADR-0019). It
/// stays out of screenshots and screen sharing, and the model forgets the key when it closes.
struct RecoveryKeyView: View {
    static let windowID = "recovery-key"

    let model: MenuModel

    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Your Recovery Key")
                .font(.system(size: 20, weight: .semibold))
                .tracking(-0.3)
                .accessibilityAddTraits(.isHeader)
            Text(
                "With your sign-in, either form opens your Drives on a Mac that doesn’t have your Master Key. Keep one somewhere safe, such as a password manager."
            )
            .font(.system(size: 13))
            .lineSpacing(2)
            .foregroundStyle(Brand.ash)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.top, 6)
            if let key = model.recoveryKey {
                KeyForm(
                    title: String(localized: "24 words"), form: .words, model: model
                ) {
                    WordGrid(words: key.words)
                }
                .padding(.top, 20)
                KeyForm(title: String(localized: "Code"), form: .code, model: model) {
                    Text(verbatim: key.code)
                        .font(.system(size: 14, weight: .medium, design: .monospaced))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(14)
                        .background(Brand.lifted, in: .rect(cornerRadius: 8))
                        .overlay {
                            RoundedRectangle(cornerRadius: 8).strokeBorder(Brand.hairline, lineWidth: 1)
                        }
                }
                .padding(.top, 18)
            }
            HStack {
                Spacer()
                Button("Done") { dismissWindow(id: Self.windowID) }
                    .buttonStyle(.primary)
                    .keyboardShortcut(.defaultAction)
            }
            .padding(.top, 24)
        }
        .padding(28)
        .frame(width: 520, alignment: .topLeading)
        .background(Brand.ground)
        .foregroundStyle(Brand.ink)
        .tint(Brand.lime)
        .preferredColorScheme(.dark)
        .background(WindowSharing(hidesWindow: true))
        .onAppear {
            // A window macOS restored at launch has no key to show.
            if model.recoveryKey == nil { dismissWindow(id: Self.windowID) }
        }
        .onChange(of: model.recoveryKey == nil) { _, isGone in
            if isGone { dismissWindow(id: Self.windowID) }
        }
        .onDisappear { model.hideRecoveryKey() }
    }
}

/// One form of the key: its title and Copy above it, then the key.
private struct KeyForm<Content: View>: View {
    let title: String
    let form: RecoveryKeyForm
    let model: MenuModel
    @ViewBuilder var content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text(title)
                    .font(.system(size: 13, weight: .semibold))
                Spacer()
                Button(model.copiedRecoveryKey == form ? String(localized: "Copied") : String(localized: "Copy")) {
                    Task { await model.copyRecoveryKey(form) }
                }
                .buttonStyle(.outline)
                .accessibilityLabel(Text("Copy \(title)"))
            }
            content
        }
    }
}

/// The 24 words in four columns, read across, each with its number in mono.
struct WordGrid: View {
    let words: [String]

    private let columns = Array(repeating: GridItem(.flexible(), spacing: 8, alignment: .leading), count: 4)

    var body: some View {
        LazyVGrid(columns: columns, alignment: .leading, spacing: 12) {
            ForEach(Array(words.enumerated()), id: \.offset) { index, word in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(verbatim: "\(index + 1)")
                        .font(.system(size: 12, design: .monospaced))
                        .monospacedDigit()
                        .foregroundStyle(Brand.ash)
                        .frame(width: 18, alignment: .trailing)
                    Text(verbatim: word)
                        .font(.system(size: 14, weight: .medium))
                }
                .accessibilityElement(children: .combine)
            }
        }
        .padding(18)
        .background(Brand.lifted, in: .rect(cornerRadius: 8))
        .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(Brand.hairline, lineWidth: 1) }
    }
}

/// Keeps the window out of screenshots and screen sharing while `hidesWindow`.
struct WindowSharing: NSViewRepresentable {
    let hidesWindow: Bool

    func makeNSView(context: Context) -> SharingView { SharingView() }

    func updateNSView(_ view: SharingView, context: Context) {
        view.hidesWindow = hidesWindow
    }

    final class SharingView: NSView {
        var hidesWindow = false {
            didSet { apply() }
        }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            apply()
        }

        private func apply() {
            window?.sharingType = hidesWindow ? .none : .readOnly
        }
    }
}
