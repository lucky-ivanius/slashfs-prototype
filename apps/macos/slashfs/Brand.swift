import AppKit
import SlashfsKit
import SwiftUI

/// The look of the app's own windows, from slashfs.com's design system (DESIGN.md in the
/// slashfs-website repo): a dark ground, ink-tinted greys, 8% hairlines, and one lime
/// action per screen. The menu stays a native menu and takes none of this.
enum Brand {
    /// The lime of the logo's slash. It fills the one primary button per screen and nothing
    /// larger; text on it is `ground`.
    static let lime = Color(red: 0xCC / 255, green: 1, blue: 0)
    /// The window's ground.
    static let ground = Color(red: 0x03 / 255, green: 0x08 / 255, blue: 0x0A / 255)
    /// The one raised surface: cards, always edged with `hairline`.
    static let lifted = Color(red: 0x08 / 255, green: 0x0D / 255, blue: 0x0F / 255)
    /// Headings and primary text.
    static let ink = Color(red: 0xFC / 255, green: 0xFC / 255, blue: 0xFE / 255)
    /// Reading text and labels. 7.8:1 on the ground.
    static let ash = Color(red: 0x9F / 255, green: 0xA1 / 255, blue: 0xA3 / 255)
    /// Every border.
    static let hairline = ink.opacity(0.08)
    /// The hover fill of outline buttons and cards.
    static let hoverVeil = ink.opacity(0.04)
    /// The border of outline buttons, at 3:1 on the ground.
    static let controlEdge = ink.opacity(0.36)
    /// What went wrong. macOS's own red, lifted for the dark ground.
    static let problem = Color(red: 1, green: 0.42, blue: 0.38)

    /// The UI's ease-out, for state changes the user caused.
    static let easeOut = Animation.timingCurve(0.23, 1, 0.32, 1, duration: 0.15)
    /// The step change in the setup window.
    static let stepChange = Animation.timingCurve(0.23, 1, 0.32, 1, duration: 0.26)
}

/// A 36pt button with a 6pt radius that scales to 0.97 while pressed. `.primary` is lime
/// with dark text, for the one main action on a screen; `.outline` is the ground with a
/// control edge.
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

/// A field on the dark ground: the lifted surface and a border that turns lime while it
/// has the focus.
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

/// A field's border: the control edge, or a 2pt lime ring while it has the focus.
struct FieldBorder: View {
    var isFocused: Bool

    var body: some View {
        RoundedRectangle(cornerRadius: 6)
            .strokeBorder(isFocused ? Brand.lime : Brand.controlEdge, lineWidth: isFocused ? 2 : 1)
    }
}

/// A button's title, with a spinner before it while its action waits for the Client.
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
    /// Opens window `id` in front. A menu bar app isn't active, so its window would open
    /// behind the others.
    @MainActor func inFront(id: String) {
        self(id: id)
        NSApplication.shared.activate()
    }
}

/// A problem: what went wrong in a line, and what to do about it under it.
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

/// A 1pt line between rows, at the hairline's 8% of the ink.
struct Hairline: View {
    var body: some View {
        Rectangle()
            .fill(Brand.hairline)
            .frame(height: 1)
            .accessibilityHidden(true)
    }
}
