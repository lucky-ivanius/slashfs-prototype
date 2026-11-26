import Foundation

/// The Agents an Admin has, as the Agents window shows them.
public enum AgentsState: Equatable, Sendable {
    /// Not asked yet, or not signed in.
    case notListed
    /// Asking the Client.
    case listing
    /// The Agents, newest first.
    case listed([AgentInfo])
    /// The Client couldn't list them. It holds the Client's detail.
    case failed(String)
}

/// Why "New Agent…" or "Remove" didn't go on.
public enum AgentProblem: Equatable, Sendable {
    case nameInvalid(DriveNameProblem)
    /// No Drive was picked.
    case needsDrives
    /// The Drives picked are in more than one Workspace.
    case severalWorkspaces
    /// The account is no Admin of the Drives' Workspace.
    case notAdmin
    /// Making the Agent failed some other way. It holds the Client's detail.
    case createFailed(String)
    /// Removing the Agent named `agent` failed. It holds the Client's detail.
    case removeFailed(agent: String, String)

    init(creating error: any Error) {
        self =
            switch error as? ClientError {
            case .AgentNameInvalid(let problem): .nameInvalid(problem)
            case .AgentNeedsDrives: .needsDrives
            case .AgentDrivesInSeveralWorkspaces: .severalWorkspaces
            case .NotAdmin: .notAdmin
            default: .createFailed(MenuModel.detail(of: error))
            }
    }

    /// What went wrong, in a line.
    public var title: String {
        switch self {
        case .nameInvalid(.empty): String(localized: "Give the Agent a name")
        case .nameInvalid(.tooLong): String(localized: "Use a name of 64 characters or fewer")
        case .nameInvalid(.edgeSpace): String(localized: "An Agent name can’t start or end with a space")
        case .nameInvalid(.controlCharacter):
            String(localized: "An Agent name can’t have tabs or line breaks in it")
        case .nameInvalid(.slash), .nameInvalid(.leadingDot):
            String(localized: "That can’t be an Agent name")
        case .needsDrives: String(localized: "Pick at least one Drive")
        case .severalWorkspaces: String(localized: "Pick Drives of one Workspace")
        case .notAdmin: String(localized: "Only the Workspace’s Admins can make its Agents")
        case .createFailed: String(localized: "Couldn’t make the Agent")
        case .removeFailed(let agent, _): String(localized: "Couldn’t remove \(agent)")
        }
    }

    /// The Client's detail, if there is one.
    public var detail: String? {
        switch self {
        case .nameInvalid, .needsDrives, .severalWorkspaces, .notAdmin: nil
        case .createFailed(let detail), .removeFailed(_, let detail): detail
        }
    }
}

// MARK: - The Agents window

extension MenuModel {
    /// Whether "Agents…" shows in the menu: for an Admin, once this Mac is set up. Every
    /// account is the Admin of its personal Workspace.
    public var isAdmin: Bool {
        guard case .signedIn = signIn, onboarding == nil, case .listed = drives else { return false }
        return true
    }

    /// "Agents…", for an Admin.
    var agentsEntries: [MenuEntry] {
        isAdmin ? [.button(String(localized: "Agents…"), .showAgents)] : []
    }

    /// Lists the Agents, as when the Agents window opens.
    public func listAgents() async {
        guard let client, isAdmin else { return }
        if case .listed = agents {} else { agents = .listing }
        do {
            let listed = try await client.agents()
            guard isAdmin else { return }
            agents = .listed(listed.sorted { $0.createdAt > $1.createdAt })
        } catch {
            guard isAdmin else { return }
            agents = .failed(Self.detail(of: error))
        }
    }

    /// The Drives an Agent can be made for: the ones this Mac opens, in the Workspaces the
    /// account is an Admin of.
    public var agentDriveOptions: [DriveInfo] {
        guard case .listed(let list) = drives else { return [] }
        let admin = Set(list.workspaces.filter(\.admin).map(\.id))
        return list.drives.filter { admin.contains($0.workspaceId) }
    }

    /// Makes an Agent called `name` for `choices`, a Drive ID and its access each. Once it is
    /// made, its token shows, once. Returns whether it was made.
    @discardableResult
    public func createAgent(named name: String, drives choices: [String: AgentAccess]) async -> Bool {
        guard let client, isAdmin, !isCreatingAgent else { return false }
        isCreatingAgent = true
        defer { isCreatingAgent = false }
        agentProblem = nil
        let picked = agentDriveOptions.compactMap { drive in
            choices[drive.id].map { AgentDriveChoice(driveId: drive.id, access: $0) }
        }
        guard !picked.isEmpty else {
            agentProblem = .needsDrives
            return false
        }
        do {
            let made = try await client.createAgent(name: Self.trimmed(name), drives: picked)
            newAgent = made
            copiedAgentToken = false
            await listAgents()
            return true
        } catch {
            agentProblem = AgentProblem(creating: error)
            return false
        }
    }

    /// Copies the new Agent's token.
    public func copyAgentToken() {
        guard let newAgent else { return }
        copy(newAgent.token)
        copiedAgentToken = true
    }

    /// Forgets the new Agent's token, as when the Admin is done with it. It can't be shown
    /// again.
    public func hideAgentToken() {
        newAgent = nil
        copiedAgentToken = false
    }

    /// Clears what went wrong with the last "New Agent…" or "Remove".
    public func clearAgentProblem() {
        agentProblem = nil
    }

    /// Removes `agent`. Its token stops working at once.
    public func removeAgent(_ agent: AgentInfo) async {
        guard let client, isAdmin, !removingAgents.contains(agent.id) else { return }
        removingAgents.insert(agent.id)
        defer { removingAgents.remove(agent.id) }
        agentProblem = nil
        do {
            try await client.removeAgent(workspaceId: agent.workspaceId, agentId: agent.id)
            if case .listed(let listed) = agents {
                agents = .listed(listed.filter { $0.id != agent.id })
            }
            if newAgent?.agent.id == agent.id {
                hideAgentToken()
            }
        } catch {
            agentProblem = .removeFailed(agent: agent.name, Self.detail(of: error))
        }
    }

    /// The Agent's Drives and what it may do with each, such as
    /// "Notes: read and write · Docs: read-only".
    public func drivesLine(of agent: AgentInfo) -> String {
        agent.drives.map { drive in
            let name = drive.name ?? String(localized: "A Drive this Mac doesn’t open")
            return "\(name): \(Self.accessWord(drive.access))"
        }
        .joined(separator: " · ")
    }

    /// When the Agent last connected, such as "Last connected 3 May 2026 at 10:41".
    public func lastConnectedLine(of agent: AgentInfo) -> String {
        guard let at = agent.lastConnectedAt else { return String(localized: "Never connected") }
        return String(localized: "Last connected \(format.dateAndTime(at))")
    }

    /// What an Agent may do with a Drive, in a few words.
    public static func accessWord(_ access: AgentAccess) -> String {
        switch access {
        case .readWrite: String(localized: "read and write")
        case .readOnly: String(localized: "read-only")
        }
    }

    /// Forgets the Agents and any token that shows, as at Sign Out.
    func forgetAgents() {
        agents = .notListed
        agentProblem = nil
        hideAgentToken()
    }
}

extension MenuFormat {
    /// The date and time of `date`, such as "3 May 2026 at 10:41".
    func dateAndTime(_ date: Date) -> String {
        var style = Date.FormatStyle(date: .abbreviated, time: .shortened, locale: locale)
        style.timeZone = timeZone
        return date.formatted(style)
    }
}
