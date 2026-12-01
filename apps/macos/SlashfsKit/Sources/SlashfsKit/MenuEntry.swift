public enum MenuEntry: Equatable, Sendable {
    case label(String)
    case button(String, MenuAction)
    case toggle(String, isOn: Bool, MenuAction?)
    case submenu(String, subtitle: String, [MenuEntry])
    case divider
}

public enum MenuAction: Equatable, Sendable {
    case signIn
    case cancelSignIn
    case signOut
    case openInFinder(String)
    case setMounted(String, Bool)
    case newDrive
    case showOnboarding
    case showUploadWait
    case showRecoveryKey
    case showAgents
    case newWorkspace
    case inviteMember
    case acceptInvitation(String)
    case declineInvitation(String)
}
