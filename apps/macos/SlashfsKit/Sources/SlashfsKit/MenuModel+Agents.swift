import Foundation

public enum AgentsState: Equatable, Sendable {
    case notListed
    case listing
    case listed([AgentInfo])
    case failed(String)
}

public enum AgentProblem: Equatable, Sendable {
    case nameInvalid(DriveNameProblem)
    case needsDrives
    case severalWorkspaces
    case notAdmin
    case createFailed(String)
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

    public var detail: String? {
        switch self {
        case .nameInvalid, .needsDrives, .severalWorkspaces, .notAdmin: nil
        case .createFailed(let detail), .removeFailed(_, let detail): detail
        }
    }
}

extension MenuModel {
    /// True once this Mac is set up, since every account is the Admin of its personal Workspace
    public var isAdmin: Bool {
        guard case .signedIn = signIn, onboarding == nil, case .listed = drives else { return false }
        return true
    }

    var agentsEntries: [MenuEntry] {
        isAdmin ? [.button(String(localized: "Agents…"), .showAgents)] : []
    }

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

    public var agentDriveOptions: [DriveInfo] {
        guard case .listed(let list) = drives else { return [] }
        let admin = Set(list.workspaces.filter(\.admin).map(\.id))
        return list.drives.filter { admin.contains($0.workspaceId) }
    }

/// Makes an Agent for `choices`, access by Drive ID. Its token shows in `newAgent` once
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

    public func copyAgentToken() {
        guard let newAgent else { return }
        copy(newAgent.token)
        copiedAgentToken = true
    }

    /// Forgets the new Agent's token for good. It can't be shown again
    public func hideAgentToken() {
        newAgent = nil
        copiedAgentToken = false
    }

    public func clearAgentProblem() {
        agentProblem = nil
    }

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

    public func drivesLine(of agent: AgentInfo) -> String {
        agent.drives.map { drive in
            let name = drive.name ?? String(localized: "A Drive this Mac doesn’t open")
            return "\(name): \(Self.accessWord(drive.access))"
        }
        .joined(separator: " · ")
    }

    public func lastConnectedLine(of agent: AgentInfo) -> String {
        guard let at = agent.lastConnectedAt else { return String(localized: "Never connected") }
        return String(localized: "Last connected \(format.dateAndTime(at))")
    }

    public static func accessWord(_ access: AgentAccess) -> String {
        switch access {
        case .readWrite: String(localized: "read and write")
        case .readOnly: String(localized: "read-only")
        }
    }

    func forgetAgents() {
        agents = .notListed
        agentProblem = nil
        hideAgentToken()
    }
}

extension MenuFormat {
    func dateAndTime(_ date: Date) -> String {
        var style = Date.FormatStyle(date: .abbreviated, time: .shortened, locale: locale)
        style.timeZone = timeZone
        return date.formatted(style)
    }
}
