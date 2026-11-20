/// One line of the menu bar menu, above its Quit item.
public enum MenuEntry: Equatable, Sendable {
    /// Text the user reads but can't choose.
    case label(String)
    /// An item that does `MenuAction`.
    case button(String, MenuAction)
}

/// What a menu item does.
public enum MenuAction: Equatable, Sendable {
    case signIn
    case cancelSignIn
    case signOut
}
