import Foundation

public enum WorkspaceProblem: Equatable, Sendable {
    case nameInvalid(DriveNameProblem)
    case workspacesOff
    case notAdmin
    case emailMissing
    case failed(String)

    init(_ error: any Error) {
        self =
            switch error as? ClientError {
            case .WorkspaceNameInvalid(let problem): .nameInvalid(problem)
            case .WorkspacesOff: .workspacesOff
            case .NotAdmin: .notAdmin
            default: .failed(MenuModel.detail(of: error))
            }
    }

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
        case .failed: String(localized: "That didn’t work")
        }
    }

    public var detail: String? {
        switch self {
        case .failed(let detail): detail
        case .nameInvalid, .workspacesOff, .notAdmin, .emailMissing: nil
        }
    }
}

extension MenuModel {
    public var workspaces: [WorkspaceInfo] {
        guard case .listed(let list) = drives else { return [] }
        return list.workspaces
    }

    public var groupsByWorkspace: Bool {
        workspaces.contains { !$0.personal }
    }

    public var newDriveWorkspaces: [WorkspaceInfo] {
        workspaces
    }

    public var memberWorkspaces: [WorkspaceInfo] {
        workspaces.filter { !$0.personal && $0.admin }
    }

    public func name(of workspace: WorkspaceInfo) -> String {
        workspace.personal ? String(localized: "Personal") : workspace.name ?? workspace.id
    }

    public func memberWarning(for id: String) -> String {
        let name = workspaces.first { $0.id == id }.map(name(of:)) ?? String(localized: "this Workspace")
        return String(
            localized:
                "If they accept, they’ll read and change every Drive in \(name), and see its past versions too, including files deleted before they joined."
        )
    }

    public var invitations: [InvitationInfo] {
        guard case .listed(let list) = drives else { return [] }
        return list.invitations
    }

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

    /// Opens Clerk's accept link in the browser, then lists the Drives every few seconds, for up
    /// to 10 minutes, until the invitation is gone. `false` when there is no link
    public func acceptInvitation(_ workspaceId: String) async -> Bool {
        guard case .signedIn = signIn,
            let invitation = invitations.first(where: { $0.workspaceId == workspaceId })
        else { return false }
        problem = nil
        guard let link = invitation.acceptUrl.flatMap(URL.init(string:)), link.scheme == "https"
        else {
            problem = .invitationLinkMissing(workspace: invitation.workspaceName)
            return false
        }
        openURL(link)
        followAccepting(workspaceId)
        return true
    }

    private func followAccepting(_ workspaceId: String) {
        followingAccept?.cancel()
        let interval = acceptCheckInterval
        followingAccept = Task { [weak self] in
            for _ in 0..<60 {
                try? await Task.sleep(for: interval)
                guard let self, !Task.isCancelled else { return }
                await self.refresh()
                if !self.invitations.contains(where: { $0.workspaceId == workspaceId }) { return }
            }
        }
    }

    public func declineInvitation(_ workspaceId: String) async -> Bool {
        guard let client, case .signedIn = signIn, !answeringInvitations.contains(workspaceId)
        else { return false }
        let name = invitations.first { $0.workspaceId == workspaceId }?.workspaceName ?? workspaceId
        answeringInvitations.insert(workspaceId)
        defer { answeringInvitations.remove(workspaceId) }
        problem = nil
        do {
            try await client.declineInvitation(workspaceId: workspaceId)
        } catch {
            problem = .invitationFailed(workspace: name, Self.detail(of: error))
            await listDrives(quietly: true)
            return false
        }
        await listDrives(quietly: true)
        return true
    }

    public func clearWorkspaceProblem() {
        workspaceProblem = nil
    }

    public func clearMemberProblem() {
        memberProblem = nil
        invitedMember = nil
    }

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
        if case .listed(let list) = drives {
            for workspace in list.joining {
                entries.append(.label(String(localized: "Joining \(name(of: workspace))…")))
                entries.append(
                    .label(String(localized: "Its Drives show once an Admin’s slashfs lets you in")))
            }
        }
        return entries.isEmpty ? [] : entries + [.divider]
    }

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

    /// `id` if it names a shared Workspace, or `nil`, which the Client takes as the personal one
    func sharedID(_ id: String?) -> String? {
        guard let id, workspaces.contains(where: { $0.id == id && !$0.personal }) else {
            return nil
        }
        return id
    }

    func forgetWorkspaces() {
        workspaceProblem = nil
        followingAccept?.cancel()
        followingAccept = nil
        clearMemberProblem()
    }
}
