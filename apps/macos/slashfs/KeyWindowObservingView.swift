import SwiftUI

/// An empty view that says when the window it is in becomes key and stops being key.
final class KeyWindowObservingView: NSView {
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
