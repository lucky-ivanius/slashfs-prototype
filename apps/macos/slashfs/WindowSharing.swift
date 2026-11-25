import AppKit
import SwiftUI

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
