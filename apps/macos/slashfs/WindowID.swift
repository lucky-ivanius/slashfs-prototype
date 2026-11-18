/// The IDs of the App's windows, for `openWindow` and `dismissWindow`, and for telling the
/// state model which are open.
enum WindowID {
    /// The menu bar item's window. It isn't opened with `openWindow`.
    static let menu = "menu"
    /// Onboarding, which signs this Mac in and sets slashfs up or recovers it.
    static let onboarding = "onboarding"
    /// "New Drive…", which makes a Drive by name.
    static let newDrive = "new-drive"
}
