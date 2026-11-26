import Foundation

/// Why "New Workspace…" or "Add Member…" didn't go on.
public enum WorkspaceProblem: Equatable, Sendable {
    case nameInvalid(DriveNameProblem)
    /// The account may make no shared Workspaces yet, as in the alpha.
    case workspacesOff
    /// The account is no Admin of the Workspace.
    case notAdmin
    /// No email address was given.
    case emailMissing
    /// No slashfs account has the email address.
    case accountNotFound
    /// The account with the email address hasn't set slashfs up yet.
    case accountNotSetUp
    /// Anything else. It holds the Client's detail.
    case failed(String)

    init(_ error: any Error) {
        self =
            switch error as? ClientError {
            case .WorkspaceNameInvalid(let problem): .nameInvalid(problem)
            case .WorkspacesOff: .workspacesOff
            case .NotAdmin: .notAdmin
            case .AccountNotFound: .accountNotFound
            case .AccountNotSetUp: .accountNotSetUp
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
        case .notAdmin: String(localized: "Only the Workspace’s Admins can add Members")
        case .emailMissing: String(localized: "Enter the email of their slashfs account")
        case .accountNotFound: String(localized: "No slashfs account has that email")
        case .accountNotSetUp: String(localized: "They haven’t set slashfs up yet")
        case .failed: String(localized: "That didn’t work")
        }
    }

    /// More about what went wrong, if there is more to say.
    public var detail: String? {
        switch self {
        case .accountNotSetUp:
            String(localized: "Ask them to open slashfs and sign in once, then add them again.")
        case .failed(let detail): detail
        case .nameInvalid, .workspacesOff, .notAdmin, .emailMissing, .accountNotFound: nil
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

    /// The shared Workspaces "Add Member…" can add to: the ones the account is an Admin of.
    public var memberWorkspaces: [WorkspaceInfo] {
        workspaces.filter { !$0.personal && $0.admin }
    }

    /// A Workspace's name as the menu shows it. The personal Workspace is "Personal".
    public func name(of workspace: WorkspaceInfo) -> String {
        workspace.personal ? String(localized: "Personal") : workspace.name ?? workspace.id
    }

    /// What adding a Member to Workspace `id` shares, said before they are added.
    public func memberWarning(for id: String) -> String {
        let name = workspaces.first { $0.id == id }.map(name(of:)) ?? String(localized: "this Workspace")
        return String(
            localized:
                "They’ll read and change every Drive in \(name), and see its past versions too, including files deleted before they joined."
        )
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

    /// Adds the slashfs account with the email address `email` to the shared Workspace
    /// `workspaceId`, from "Add Member…". Returns whether they were added.
    public func addMember(email: String, to workspaceId: String) async -> Bool {
        guard let client, case .signedIn = signIn, !isAddingMember else { return false }
        memberProblem = nil
        addedMember = nil
        let email = Self.trimmed(email)
        guard !email.isEmpty else {
            memberProblem = .emailMissing
            return false
        }
        isAddingMember = true
        defer { isAddingMember = false }
        do {
            try await client.addMember(workspaceId: workspaceId, email: email)
            addedMember = email
            return true
        } catch {
            memberProblem = WorkspaceProblem(error)
            return false
        }
    }

    /// Forgets why the last "New Workspace…" failed, as when its window opens again.
    public func clearWorkspaceProblem() {
        workspaceProblem = nil
    }

    /// Forgets the last "Add Member…", as when its window opens again.
    public func clearMemberProblem() {
        memberProblem = nil
        addedMember = nil
    }

    /// "New Workspace…" while the account may make one, and "Add Member…" for an Admin of a
    /// shared Workspace, once this Mac is set up and the Drives are listed.
    var workspaceEntries: [MenuEntry] {
        guard onboarding == nil, case .listed(let list) = drives else { return [] }
        var entries: [MenuEntry] = []
        if list.canCreateWorkspaces {
            entries.append(.button(String(localized: "New Workspace…"), .newWorkspace))
        }
        if !memberWorkspaces.isEmpty {
            entries.append(.button(String(localized: "Add Member…"), .addMember))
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
        clearMemberProblem()
    }
}
