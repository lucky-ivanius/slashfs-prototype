import SwiftUI

/// Tells when the menu bar item's window opens and closes. That window becomes key when it
/// opens, and stops being key when it closes.
struct MenuWindowObserver: NSViewRepresentable {
    /// Called with `true` when the window opens, and `false` when it closes.
    let isOpenChanged: (Bool) -> Void

    func makeNSView(context: Context) -> KeyWindowObservingView {
        KeyWindowObservingView(isOpenChanged: isOpenChanged)
    }

    func updateNSView(_ view: KeyWindowObservingView, context: Context) {
        view.isOpenChanged = isOpenChanged
    }
}
