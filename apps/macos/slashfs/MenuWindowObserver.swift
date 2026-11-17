import AppKit
import SwiftUI

/// Tells when the menu bar item's window opens and closes. That window becomes key when it
/// opens, and stops being key when it closes.
struct MenuWindowObserver: NSViewRepresentable {
    /// Called with `true` when the window opens, and `false` when it closes.
    let isOpenChanged: (Bool) -> Void

    func makeNSView(context: Context) -> ObservingView {
        ObservingView(isOpenChanged: isOpenChanged)
    }

    func updateNSView(_ view: ObservingView, context: Context) {
        view.isOpenChanged = isOpenChanged
    }

    /// An empty view that watches the window it is in.
    final class ObservingView: NSView {
        var isOpenChanged: (Bool) -> Void
        private var observers: [any NSObjectProtocol] = []

        init(isOpenChanged: @escaping (Bool) -> Void) {
            self.isOpenChanged = isOpenChanged
            super.init(frame: .zero)
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("not used from a nib")
        }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            for observer in observers {
                NotificationCenter.default.removeObserver(observer)
            }
            observers = []
            guard let window else { return }
            for (name, isOpen) in [
                (NSWindow.didBecomeKeyNotification, true),
                (NSWindow.didResignKeyNotification, false),
            ] {
                let observer = NotificationCenter.default.addObserver(
                    forName: name, object: window, queue: .main
                ) { [weak self] _ in
                    MainActor.assumeIsolated {
                        self?.isOpenChanged(isOpen)
                    }
                }
                observers.append(observer)
            }
        }
    }
}
