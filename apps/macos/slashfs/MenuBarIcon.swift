import AppKit
import SlashfsKit
import SwiftUI

struct MenuBarIcon: View {
    let model: MenuModel

    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Image(nsImage: model.showsBadge ? Self.badged : Self.plain)
            .accessibilityLabel(Text(verbatim: model.iconDescription))
            .task {
                await model.start()
            }
            .onChange(of: model.onboardingWindowRequests) {
                openWindow.inFront(id: OnboardingView.windowID)
            }
            .onChange(of: model.uploadWaitWindowRequests) {
                openWindow.inFront(id: UploadWaitView.windowID)
            }
            .onChange(of: model.recoveryKeyWindowRequests) {
                openWindow.inFront(id: RecoveryKeyView.windowID)
            }
    }

    private static let plain = NSImage(resource: .menuBarIcon)

    private static let badged: NSImage = {
        let mark = NSImage(resource: .menuBarIcon)
        let size = mark.size
        let image = NSImage(size: size, flipped: false) { rect in
            mark.draw(in: rect)
            let diameter = size.height * 0.5
            let dot = NSRect(
                x: rect.maxX - diameter, y: rect.maxY - diameter, width: diameter,
                height: diameter)
            let gap: CGFloat = 1.5
            NSGraphicsContext.current?.compositingOperation = .clear
            NSBezierPath(ovalIn: dot.insetBy(dx: -gap, dy: -gap)).fill()
            NSGraphicsContext.current?.compositingOperation = .sourceOver
            NSColor.black.setFill()
            NSBezierPath(ovalIn: dot).fill()
            return true
        }
        image.isTemplate = true
        return image
    }()
}
