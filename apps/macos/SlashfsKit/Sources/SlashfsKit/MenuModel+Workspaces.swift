import Foundation

/// Why "New Workspace…" or "Invite Member…" didn't go on.
public enum WorkspaceProblem: Equatable, Sendable {
    case nameInvalid(DriveNameProblem)
    /// The account may make no shared Workspaces yet, as in the alpha.
    case workspacesOff
    /// The account is no Admin of the Workspace.
    case notAdmin
    /// No email address was given.
    case emailMissing
    /// The email address has as many invitations waiting as it may have.
    case tooManyInvitations
    /// Anything else. It holds the Client's detail.
    case failed(String)

    init(_ error: any Error) {
        self =
            switch error as? ClientError {
            case .WorkspaceNameInvalid(let problem): .nameInvalid(problem)
            case .WorkspacesOff: .workspacesOff
            case .NotAdmin: .notAdmin
            case .TooManyInvitations: .tooManyInvitations
            default: .failed(MenuModel.detail(of: error))
            }
    }

    /// What went wrong, in a line.
    public var title: String {
        switch self {
        case .nameInvalid(.empty): String(localized: "Give the Workspace a name")
        case .nameInvalid(.tooLong): String(localized: "Use a name of 64 characters or fewer")
        case .nameInvalid(.edgeSpace):
            String(localized: "A Workspace name can’t start or end with a space")
        case .nameInvalid(.controlCharacter):
            String(localized: "A Workspace name can’t have tabs or line breaks in it")
        case .nameInvalid(.slash), .nameInvalid(.leadingDot):
            String(localized: "That can’t be a Workspace name")
        case .workspacesOff: String(localized: "Shared Workspaces aren’t open yet")
        case .notAdmin: String(localized: "Only the Workspace’s Admins can invite Members")
        case .emailMissing: String(localized: "Enter the email they sign in to slashfs with")
        case .tooManyInvitations:
            String(localized: "That email has too many invitations waiting")
        case .failed: String(localized: "That didn’t work")
        }
    }

    /// More about what went wrong, if there is more to say.
    public var detail: String? {
        switch self {
        case .failed(let detail): detail
        case .nameInvalid, .workspacesOff, .notAdmin, .emailMissing, .tooManyInvitations: nil
        }
    }
}

// MARK: - Workspaces

extension MenuModel {
    /// The Workspaces this Mac opens, the personal one first, once the Drives are listed.
    public var workspaces: [WorkspaceInfo] {
        guard case .listed(let list) = drives else { return [] }
        return list.workspaces
    }

    /// Whether the menu groups the Drives by Workspace: once the account belongs to a shared
    /// one.
    public var groupsByWorkspace: Bool {
        workspaces.contains { !$0.personal }
    }

    /// The Workspaces "New Drive…" can make a Drive in: every one this Mac opens.
    public var newDriveWorkspaces: [WorkspaceInfo] {
        workspaces
    }

    /// The shared Workspaces "Invite Member…" can invite to: the ones the account is an Admin
    /// of.
    public var memberWorkspaces: [WorkspaceInfo] {
        workspaces.filter { !$0.personal && $0.admin }
    }

    /// A Workspace's name as the menu shows it. The personal Workspace is "Personal".
    public func name(of workspace: WorkspaceInfo) -> String {
        workspace.personal ? String(localized: "Personal") : workspace.name ?? workspace.id
    }

    /// What inviting a Member to Workspace `id` shares, said before they are invited.
    public func memberWarning(for id: String) -> String {
        let name = workspaces.first { $0.id == id }.map(name(of:)) ?? String(localized: "this Workspace")
        return String(
            localized:
                "If they accept, they’ll read and change every Drive in \(name), and see its past versions too, including files deleted before they joined."
        )
    }

    /// The invitations to shared Workspaces waiting for the user, once the Drives are listed.
    public var invitations: [InvitationInfo] {
        guard case .listed(let list) = drives else { return [] }
        return list.invitations
    }

    /// Makes a shared Workspace called `name`, from "New Workspace…". Returns whether it was
    /// made. It shows in the menu with no Drives yet.
    public func createWorkspace(named name: String) async -> Bool {
        guard let client, case .signedIn = signIn, !isCreatingWorkspace else { return false }
        isCreatingWorkspace = true
        defer { isCreatingWorkspace = false }
        workspaceProblem = nil
        do {
            _ = try await client.createWorkspace(name: Self.trimmed(name))
            await listDrives()
            return true
        } catch {
            workspaceProblem = WorkspaceProblem(error)
            return false
        }
    }

    /// Invites `email` to the shared Workspace `workspaceId`, from "Invite Member…". Returns
    /// whether it was sent. It reads the same whether or not a slashfs account has the email.
    public func inviteMember(email: String, to workspaceId: String) async -> Bool {
        guard let client, case .signedIn = signIn, !isInvitingMember else { return false }
        memberProblem = nil
        invitedMember = nil
        let email = Self.trimmed(email)
        guard !email.isEmpty else {
            memberProblem = .emailMissing
            return false
        }
        isInvitingMember = true
        defer { isInvitingMember = false }
        do {
            try await client.inviteMember(workspaceId: workspaceId, email: email)
            invitedMember = email
            return true
        } catch {
            memberProblem = WorkspaceProblem(error)
            return false
        }
    }

    /// Accepts the invitation to the shared Workspace `workspaceId`, from the menu. The menu
    /// then says the user is joining it, until an Admin's app lets this Mac open it. Returns
    /// whether it was accepted.
    public func acceptInvitation(_ workspaceId: String) async -> Bool {
        await answer(workspaceId) { client, name in
            try await client.acceptInvitation(workspaceId: workspaceId)
            self.joining[workspaceId] = name
        }
    }

    /// Declines the invitation to the shared Workspace `workspaceId`, from the menu, which
    /// then goes. Returns whether it was declined.
    public func declineInvitation(_ workspaceId: String) async -> Bool {
        await answer(workspaceId) { client, _ in
            try await client.declineInvitation(workspaceId: workspaceId)
        }
    }

    /// Answers the invitation to `workspaceId` with `call`, then lists the Drives again.
    private func answer(
        _ workspaceId: String,
        with call: (any SlashfsClient, String) async throws -> Void
    ) async -> Bool {
        guard let client, case .signedIn = signIn, !answeringInvitations.contains(workspaceId)
        else { return false }
        let name = invitations.first { $0.workspaceId == workspaceId }?.workspaceName ?? workspaceId
        answeringInvitations.insert(workspaceId)
        defer { answeringInvitations.remove(workspaceId) }
        problem = nil
        do {
            try await call(client, name)
        } catch {
            problem =
                switch error as? ClientError {
                case .InvitationNotFound: .invitationGone(workspace: name)
                case .AccountNotSetUp:
                    .invitationFailed(
                        workspace: name, String(localized: "Finish setting up slashfs on this Mac first"))
                default: .invitationFailed(workspace: name, Self.detail(of: error))
                }
            await listDrives(quietly: true)
            return false
        }
        await listDrives(quietly: true)
        return true
    }

    /// Stops saying the user is joining the Workspaces `list` opens.
    func forgetJoined(openedIn list: DriveList) {
        for workspace in list.workspaces where joining[workspace.id] != nil {
            joining[workspace.id] = nil
        }
    }

    /// Forgets why the last "New Workspace…" failed, as when its window opens again.
    public func clearWorkspaceProblem() {
        workspaceProblem = nil
    }

    /// Forgets the last "Invite Member…", as when its window opens again.
    public func clearMemberProblem() {
        memberProblem = nil
        invitedMember = nil
    }

    /// Each invitation waiting for the user, with Accept and Decline, then each Workspace
    /// they joined that waits for an Admin's app to let this Mac in. Nothing else of an
    /// invitation's Workspace shows.
    var invitationEntries: [MenuEntry] {
        guard onboarding == nil, case .listed = drives else { return [] }
        var entries: [MenuEntry] = invitations.map { invitation in
            let id = invitation.workspaceId
            let from =
                invitation.invitedByName.map { String(localized: "From \($0)") }
                ?? String(localized: "Waiting for you to accept")
            return .submenu(
                String(localized: "Invitation to \(invitation.workspaceName)"), subtitle: from,
                [
                    .button(String(localized: "Accept"), .acceptInvitation(id)),
                    .button(String(localized: "Decline"), .declineInvitation(id)),
                ])
        }
        for name in joining.values.sorted() {
            entries.append(.label(String(localized: "Joining \(name)…")))
            entries.append(.label(String(localized: "Its Drives show once an Admin’s slashfs lets you in")))
        }
        return entries.isEmpty ? [] : entries + [.divider]
    }

    /// "New Workspace…" while the account may make one, and "Invite Member…" for an Admin of
    /// a shared Workspace, once this Mac is set up and the Drives are listed.
    var workspaceEntries: [MenuEntry] {
        guard onboarding == nil, case .listed(let list) = drives else { return [] }
        var entries: [MenuEntry] = []
        if list.canCreateWorkspaces {
            entries.append(.button(String(localized: "New Workspace…"), .newWorkspace))
        }
        if !memberWorkspaces.isEmpty {
            entries.append(.button(String(localized: "Invite Member…"), .inviteMember))
        }
        return entries
    }

    /// `id`, if it names a shared Workspace. The Client makes a Drive in the personal one when
    /// it is told no Workspace, which also sets the account up the first time.
    func sharedID(_ id: String?) -> String? {
        guard let id, workspaces.contains(where: { $0.id == id && !$0.personal }) else {
            return nil
        }
        return id
    }

    /// Forgets the Workspace windows' state, as at Sign Out.
    func forgetWorkspaces() {
        workspaceProblem = nil
        joining = [:]
        clearMemberProblem()
    }
}
