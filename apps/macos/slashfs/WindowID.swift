/// The IDs of the App's windows, for `openWindow` and `dismissWindow`, and for telling the
/// state model which are open.
enum WindowID {
    /// The menu bar item's window. It isn't opened with `openWindow`.
    static let menu = "menu"
    /// Onboarding, which signs this Mac in.
    static let onboarding = "onboarding"
}
