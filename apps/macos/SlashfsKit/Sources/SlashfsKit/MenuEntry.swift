/// One line of the menu bar menu, above its Quit item.
public enum MenuEntry: Equatable, Sendable {
    /// Text the user reads but can't choose. It shows dimmed, as an item that can't be
    /// chosen now does.
    case label(String)
    /// An item that does `MenuAction`.
    case button(String, MenuAction)
    /// An item with a checkmark when `isOn`. Choosing it does `MenuAction`; with none, it
    /// can't be chosen now.
    case toggle(String, isOn: Bool, MenuAction?)
    /// An item that opens `entries` as a submenu, with `subtitle` under its title.
    case submenu(String, subtitle: String, [MenuEntry])
    /// A line between groups of items.
    case divider
}

/// What a menu item does.
public enum MenuAction: Equatable, Sendable {
    case signIn
    case cancelSignIn
    case signOut
    /// Opens the mounted Drive with this ID in Finder.
    case openInFinder(String)
    /// Mounts the Drive with this ID, or unmounts it, and remembers that.
    case setMounted(String, Bool)
    /// Asks for a name and makes a Drive.
    case newDrive
    /// Shows the setup window.
    case showOnboarding
    /// Shows the window that waits for every Drive to upload what it had left.
    case showUploadWait
    /// Asks for the Mac's login password or Touch ID, then shows the Recovery Key.
    case showRecoveryKey
    /// Shows the Agents window.
    case showAgents
    /// Asks for a name and makes a shared Workspace.
    case newWorkspace
    /// Asks for an email address and invites it to a shared Workspace.
    case inviteMember
    /// Accepts the invitation to the shared Workspace with this ID.
    case acceptInvitation(String)
    /// Declines the invitation to the shared Workspace with this ID.
    case declineInvitation(String)
}
