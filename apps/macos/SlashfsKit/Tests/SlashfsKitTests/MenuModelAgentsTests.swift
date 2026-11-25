import Foundation
import SlashfsKit
import Testing

/// "Agents…" and its window, for an Admin (SPEC §5.8, ADR-0018).
@MainActor
struct MenuModelAgentsTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let pasteboard = FakePasteboard()

    static let notes = DriveInfo(id: "notes", name: "Notes")
    static let docs = DriveInfo(id: "docs", name: "Docs")
    static let tenFortyOne = Date(timeIntervalSince1970: 1_780_051_260)

    init() {
        client.have([Self.notes, Self.docs])
    }

    func started() async -> MenuModel {
        let pasteboard = pasteboard
        let model = MenuModel(
            client: client, toggles: MemoryToggles(), progress: MemoryOnboarding(),
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            copy: { pasteboard.copy($0) }, openURL: { _ in })
        await model.start()
        return model
    }

    static func agent(
        _ id: String, _ name: String, drives: [AgentDriveInfo], lastConnectedAt: Date? = nil,
        createdAt: Date = FakeClient.agentMadeAt
    ) -> AgentInfo {
        AgentInfo(
            id: id, workspaceId: "user_test", name: name, drives: drives, createdAt: createdAt,
            lastConnectedAt: lastConnectedAt)
    }

    // MARK: The menu

    @Test func agentsShowsInTheMenuAfterNewDriveOnceThisMacIsSetUp() async {
        let model = await started()

        #expect(model.isAdmin)
        let newDrive = model.menu.firstIndex(of: .button("New Drive…", .newDrive))
        let agents = model.menu.firstIndex(of: .button("Agents…", .showAgents))
        #expect(newDrive != nil && agents == newDrive.map { $0 + 1 })
    }

    @Test func agentsIsNotInTheMenuWhileSignedOutOrSettingUp() async {
        let signedOut = FakeClient()
        let model = MenuModel(
            client: signedOut, toggles: MemoryToggles(), progress: MemoryOnboarding(),
            openURL: { _ in })
        await model.start()
        let settingUp = FakeClient(account: Account(name: "Ada Lovelace"))
        let setUpModel = MenuModel(
            client: settingUp, toggles: MemoryToggles(), progress: MemoryOnboarding(),
            openURL: { _ in })
        await setUpModel.start()

        #expect(!model.isAdmin)
        #expect(!model.menu.contains(.button("Agents…", .showAgents)))
        #expect(setUpModel.onboarding != nil)
        #expect(!setUpModel.menu.contains(.button("Agents…", .showAgents)))
    }

    // MARK: The list

    @Test func theWindowListsEachAgentWithItsDrivesAccessAndLastConnection() async {
        client.haveAgents([
            Self.agent(
                "a1", "CI sandbox",
                drives: [
                    AgentDriveInfo(driveId: "notes", name: "Notes", access: .readWrite),
                    AgentDriveInfo(driveId: "docs", name: "Docs", access: .readOnly),
                ], lastConnectedAt: Self.tenFortyOne),
            Self.agent(
                "a2", "Reviewer",
                drives: [AgentDriveInfo(driveId: "gone", name: nil, access: .readOnly)],
                createdAt: FakeClient.agentMadeAt.addingTimeInterval(60)),
        ])
        let model = await started()

        await model.listAgents()

        guard case .listed(let agents) = model.agents else {
            Issue.record("the Agents are listed: \(model.agents)")
            return
        }
        #expect(agents.map(\.name) == ["Reviewer", "CI sandbox"], "newest first")
        #expect(model.drivesLine(of: agents[1]) == "Notes: read and write · Docs: read-only")
        #expect(model.drivesLine(of: agents[0]) == "A Drive this Mac doesn’t open: read-only")
        #expect(model.lastConnectedLine(of: agents[1]) == "Last connected 29 May 2026 at 10:41")
        #expect(model.lastConnectedLine(of: agents[0]) == "Never connected")
    }

    @Test func aListThatFailsSaysWhy() async {
        client.failListingAgents(with: .Failed(detail: "the Coordinator is unreachable"))
        let model = await started()

        await model.listAgents()

        #expect(model.agents == .failed("the Coordinator is unreachable"))
    }

    // MARK: New Agent

    @Test func newAgentOffersTheDrivesThisMacOpens() async {
        let model = await started()

        #expect(model.agentDriveOptions == [Self.notes, Self.docs])
    }

    @Test func aNewAgentIsMadeForThePickedDrivesAndItsTokenShowsOnce() async {
        let model = await started()

        let made = await model.createAgent(
            named: "  CI sandbox ", drives: ["docs": .readOnly, "notes": .readWrite])

        #expect(made)
        let request = client.madeAgents.first
        #expect(request?.name == "CI sandbox")
        #expect(
            request?.drives == [
                AgentDriveChoice(driveId: "notes", access: .readWrite),
                AgentDriveChoice(driveId: "docs", access: .readOnly),
            ], "in the order the Drives are listed")
        #expect(model.newAgent?.token == FakeClient.token(1))
        guard case .listed(let agents) = model.agents else {
            Issue.record("the list is read again: \(model.agents)")
            return
        }
        #expect(agents.map(\.name) == ["CI sandbox"])
    }

    @Test func copyPutsTheTokenOnThePasteboardAndDoneForgetsIt() async {
        let model = await started()
        await model.createAgent(named: "CI sandbox", drives: ["notes": .readWrite])

        model.copyAgentToken()

        #expect(pasteboard.copied == [FakeClient.token(1)])
        #expect(model.copiedAgentToken)

        model.hideAgentToken()

        #expect(model.newAgent == nil)
        #expect(!model.copiedAgentToken)
    }

    @Test func noPickedDriveMakesNothingAndSaysWhy() async {
        let model = await started()

        let made = await model.createAgent(named: "CI sandbox", drives: [:])

        #expect(!made)
        #expect(model.agentProblem == .needsDrives)
        #expect(model.agentProblem?.title == "Pick at least one Drive")
        #expect(client.madeAgents.isEmpty)
    }

    @Test func aDriveThisMacDoesntListIsNotPicked() async {
        let model = await started()

        let made = await model.createAgent(named: "CI sandbox", drives: ["elsewhere": .readWrite])

        #expect(!made)
        #expect(model.agentProblem == .needsDrives)
    }

    @Test func aNameTheClientRefusesShowsNoToken() async {
        client.failCreatingAgents(with: .AgentNameInvalid(problem: .tooLong))
        let model = await started()

        let made = await model.createAgent(named: "x", drives: ["notes": .readOnly])

        #expect(!made)
        #expect(model.newAgent == nil)
        #expect(model.agentProblem == .nameInvalid(.tooLong))
        #expect(model.agentProblem?.title == "Use a name of 64 characters or fewer")
    }

    @Test func aFailedNewAgentSaysWhyAndShowsNoToken() async {
        client.failCreatingAgents(with: .Failed(detail: "Clerk is down"))
        let model = await started()

        await model.createAgent(named: "CI sandbox", drives: ["notes": .readOnly])

        #expect(model.newAgent == nil)
        #expect(model.agentProblem == .createFailed("Clerk is down"))
        #expect(model.agentProblem?.detail == "Clerk is down")
    }

    // MARK: Remove

    @Test func removeTakesTheAgentOffTheList() async {
        let model = await started()
        await model.createAgent(named: "CI sandbox", drives: ["notes": .readWrite])
        await model.createAgent(named: "Reviewer", drives: ["docs": .readOnly])
        guard case .listed(let agents) = model.agents, let reviewer = agents.first else {
            Issue.record("two Agents are listed: \(model.agents)")
            return
        }

        await model.removeAgent(reviewer)

        #expect(client.removedAgents == [reviewer.id])
        guard case .listed(let left) = model.agents else {
            Issue.record("the Agents are still listed: \(model.agents)")
            return
        }
        #expect(left.map(\.name) == ["CI sandbox"])
        #expect(model.newAgent == nil, "the removed Agent's token shows no more")
    }

    @Test func aRemoveThatFailsKeepsTheAgentAndSaysWhy() async {
        let model = await started()
        await model.createAgent(named: "CI sandbox", drives: ["notes": .readWrite])
        client.failRemovingAgents(with: .Failed(detail: "the Coordinator is unreachable"))
        guard case .listed(let agents) = model.agents, let agent = agents.first else {
            Issue.record("one Agent is listed: \(model.agents)")
            return
        }

        await model.removeAgent(agent)

        #expect(
            model.agentProblem == .removeFailed(agent: "CI sandbox", "the Coordinator is unreachable"))
        #expect(model.agentProblem?.title == "Couldn’t remove CI sandbox")
        guard case .listed(let still) = model.agents else {
            Issue.record("the Agents are still listed: \(model.agents)")
            return
        }
        #expect(still.count == 1)
    }

    // MARK: Sign Out

    @Test func signingOutForgetsTheAgentsAndAnyTokenThatShows() async {
        let model = await started()
        await model.createAgent(named: "CI sandbox", drives: ["notes": .readWrite])

        await model.signOut()

        #expect(model.agents == .notListed)
        #expect(model.newAgent == nil)
        #expect(!model.isAdmin)
    }
}
