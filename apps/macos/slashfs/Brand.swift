import AppKit
import SlashfsKit
import SwiftUI

enum Brand {
    static let lime = Color(red: 0xCC / 255, green: 1, blue: 0)
    static let ground = Color(red: 0x03 / 255, green: 0x08 / 255, blue: 0x0A / 255)
    static let lifted = Color(red: 0x08 / 255, green: 0x0D / 255, blue: 0x0F / 255)
    static let ink = Color(red: 0xFC / 255, green: 0xFC / 255, blue: 0xFE / 255)
    static let ash = Color(red: 0x9F / 255, green: 0xA1 / 255, blue: 0xA3 / 255)
    static let hairline = ink.opacity(0.08)
    static let hoverVeil = ink.opacity(0.04)
    static let controlEdge = ink.opacity(0.36)
    static let problem = Color(red: 1, green: 0.42, blue: 0.38)

    static let easeOut = Animation.timingCurve(0.23, 1, 0.32, 1, duration: 0.15)
    static let stepChange = Animation.timingCurve(0.23, 1, 0.32, 1, duration: 0.26)
}

struct BrandButtonStyle: ButtonStyle {
    enum Kind { case primary, outline }

    var kind: Kind = .outline

    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var isHovered = false

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.system(size: 13, weight: .semibold))
            .padding(.horizontal, 18)
            .frame(minHeight: 36)
            .foregroundStyle(kind == .primary ? Brand.ground : Brand.ink)
            .background(background(pressed: configuration.isPressed), in: .rect(cornerRadius: 6))
            .overlay {
                if kind == .outline {
                    RoundedRectangle(cornerRadius: 6).strokeBorder(Brand.controlEdge, lineWidth: 1)
                }
            }
            .contentShape(.rect(cornerRadius: 6))
            .opacity(isEnabled ? 1 : 0.4)
            .scaleEffect(configuration.isPressed && !reduceMotion ? 0.97 : 1)
            .animation(reduceMotion ? nil : Brand.easeOut, value: configuration.isPressed)
            .onHover { isHovered = $0 }
    }

    private func background(pressed: Bool) -> Color {
        switch kind {
        case .primary: (isHovered || pressed) && isEnabled ? Brand.lime.opacity(0.88) : Brand.lime
        case .outline: (isHovered || pressed) && isEnabled ? Brand.hoverVeil : .clear
        }
    }
}

extension ButtonStyle where Self == BrandButtonStyle {
    static var primary: BrandButtonStyle { BrandButtonStyle(kind: .primary) }
    static var outline: BrandButtonStyle { BrandButtonStyle(kind: .outline) }
}

struct BrandFieldStyle: ViewModifier {
    var isFocused: Bool

    func body(content: Content) -> some View {
        content
            .textFieldStyle(.plain)
            .font(.system(size: 14))
            .foregroundStyle(Brand.ink)
            .padding(.horizontal, 10)
            .frame(minHeight: 32)
            .background(Brand.lifted, in: .rect(cornerRadius: 6))
            .overlay { FieldBorder(isFocused: isFocused) }
    }
}

struct FieldBorder: View {
    var isFocused: Bool

    var body: some View {
        RoundedRectangle(cornerRadius: 6)
            .strokeBorder(isFocused ? Brand.lime : Brand.controlEdge, lineWidth: isFocused ? 2 : 1)
    }
}

struct BusyLabel: View {
    let title: String
    let isBusy: Bool

    var body: some View {
        HStack(spacing: 8) {
            if isBusy {
                ProgressView().controlSize(.small).tint(Brand.ground)
            }
            Text(title)
        }
    }
}

extension OpenWindowAction {
    @MainActor func inFront(id: String) {
        self(id: id)
        NSApplication.shared.activate()
    }
}

struct ProblemText: View {
    let title: String
    let detail: String?

    init(title: String, detail: String?) {
        self.title = title
        self.detail = detail
    }

    init(_ problem: SetupProblem) {
        self.init(title: problem.title, detail: problem.detail)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Label(title, systemImage: "exclamationmark.circle.fill")
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(Brand.problem)
            if let detail {
                Text(detail)
                    .font(.system(size: 12))
                    .foregroundStyle(Brand.ash)
                    .padding(.leading, 20)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}

struct Hairline: View {
    var body: some View {
        Rectangle()
            .fill(Brand.hairline)
            .frame(height: 1)
            .accessibilityHidden(true)
    }
}
