import SlashfsKit
import SwiftUI

/// The window Quit, Sign Out and Remove This Mac show while every Drive uploads what it had
/// left: each Drive with what it has left, and a way to go on anyway after a warning. It
/// closes itself once the wait is over (SPEC §5.8).
struct UploadWaitView: View {
    static let windowID = "upload-wait"

    let model: MenuModel

    @State private var isWarning = false
    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(model.uploadWaitTitle)
                .font(.system(size: 20, weight: .semibold))
                .tracking(-0.3)
                .accessibilityAddTraits(.isHeader)
            Text(model.uploadWaitLead)
                .font(.system(size: 13))
                .lineSpacing(2)
                .foregroundStyle(Brand.ash)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 6)
            VStack(spacing: 0) {
                ForEach(model.uploadWaitRows) { row in
                    UploadWaitRowView(row: row)
                }
            }
            .overlay(alignment: .bottom) { Hairline() }
            .padding(.top, 20)
            HStack {
                Spacer()
                Button(model.leaveAnywayButton) { isWarning = true }
                    .buttonStyle(.outline)
                    .disabled(model.uploadWait?.isDiscarding ?? true)
            }
            .padding(.top, 24)
        }
        .padding(28)
        .frame(width: 440, alignment: .topLeading)
        .background(Brand.ground)
        .foregroundStyle(Brand.ink)
        .tint(Brand.lime)
        .preferredColorScheme(.dark)
        .alert(
            Text(model.leaveAnywayWarning?.title ?? ""), isPresented: $isWarning,
            presenting: model.leaveAnywayWarning
        ) { warning in
            Button(warning.confirm, role: .destructive) { model.leaveAnyway() }
            Button(warning.cancel, role: .cancel) {}
        } message: { warning in
            Text(warning.message)
        }
        .onAppear {
            // A window macOS restored at launch has no wait to show.
            if model.uploadWait == nil { dismissWindow(id: Self.windowID) }
        }
        .onChange(of: model.uploadWait == nil) { _, isOver in
            if isOver { dismissWindow(id: Self.windowID) }
        }
    }
}

/// One Drive: a spinner while it uploads, a check once it has nothing left, and what it
/// has left at the trailing edge.
private struct UploadWaitRowView: View {
    let row: UploadWaitRow

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        HStack(spacing: 10) {
            ZStack {
                switch row.state {
                case .uploading:
                    ProgressView().controlSize(.mini)
                case .uploaded:
                    Image(systemName: "checkmark.circle.fill")
                        .foregroundStyle(Brand.ink)
                case .notUploaded:
                    Image(systemName: "exclamationmark.circle.fill")
                        .foregroundStyle(Brand.problem)
                }
            }
            .font(.system(size: 13))
            .frame(width: 16, height: 16)
            .transition(.opacity)
            .accessibilityHidden(true)
            Text(verbatim: row.name)
                .font(.system(size: 13, weight: .semibold))
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer(minLength: 12)
            Text(verbatim: row.detail)
                .font(.system(size: 13))
                .monospacedDigit()
                .foregroundStyle(row.state == .notUploaded ? Brand.problem : Brand.ash)
                .lineLimit(1)
        }
        .padding(.vertical, 12)
        .overlay(alignment: .top) { Hairline() }
        .animation(reduceMotion ? nil : Brand.easeOut, value: row.state)
        .accessibilityElement(children: .combine)
    }
}

/// A 1pt line between rows, at the hairline's 8% of the ink.
struct Hairline: View {
    var body: some View {
        Rectangle()
            .fill(Brand.hairline)
            .frame(height: 1)
            .accessibilityHidden(true)
    }
}
