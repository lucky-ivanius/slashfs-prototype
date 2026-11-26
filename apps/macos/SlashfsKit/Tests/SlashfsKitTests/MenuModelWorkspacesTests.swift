import Foundation
import SlashfsKit
import Testing

/// Shared Workspaces in the menu and their windows (SPEC §5.8, ADR-0016): Drives grouped by
/// Workspace once the account belongs to a shared one, "New Workspace…", and "Add Member…"
/// for an Admin.
@MainActor
struct MenuModelWorkspacesTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))

    static let acme = WorkspaceInfo(id: "org_acme", name: "Acme", personal: false, admin: true)
    static let lab = WorkspaceInfo(id: "org_lab", name: "Lab", personal: false, admin: false)
    static let notes = DriveInfo(id: "notes", name: "Notes")
    static let plans = DriveInfo(id: "plans", name: "Plans", workspaceId: "org_acme")
    static let data = DriveInfo(id: "data", name: "Data", workspaceId: "org_lab")

    func started() async -> MenuModel {
        let model = MenuModel(
            client: client, toggles: MemoryToggles(), progress: MemoryOnboarding(),
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            openURL: { _ in })
        await model.start()
        return model
    }

    /// The menu's item titles, submenus by their titles, without dividers.
    func titles(_ model: MenuModel) -> [String] {
        model.menu.compactMap {
            switch $0 {
            case .label(let text), .button(let text, _), .toggle(let text, _, _):
                text
            case .submenu(let title, _, _):
                title
            case .divider:
                nil
            }
        }
    }

    // MARK: Grouping

    @Test func drivesAreNotGroupedWhileTheAccountHasOnlyItsPersonalWorkspace() async {
        client.have([Self.notes])
        let model = await started()

        #expect(!model.groupsByWorkspace)
        #expect(!titles(model).contains("Personal"))
    }

    @Test func drivesAreGroupedByWorkspaceOnceTheAccountBelongsToASharedOne() async {
        client.belong(to: [Self.acme, Self.lab])
        client.have([Self.plans, Self.notes, Self.data])
        let model = await started()

        #expect(model.groupsByWorkspace)
        let shown = titles(model)
        let order = ["Personal", "Notes", "Acme", "Plans", "Lab", "Data"].map {
            shown.firstIndex(of: $0)
        }
        #expect(order.allSatisfy { $0 != nil })
        #expect(order.compactMap { $0 } == order.compactMap { $0 }.sorted())
    }

    @Test func aSharedWorkspaceWithNoDrivesSaysSo() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        let shown = titles(model)
        let acme = shown.firstIndex(of: "Acme")
        #expect(acme.map { shown[$0 + 1] } == "No Drives yet")
    }

    // MARK: New Workspace…

    @Test func newWorkspaceShowsOnlyWhileTheAccountMayMakeOne() async {
        client.have([Self.notes])
        let off = await started()
        client.allowWorkspaces(true)
        let on = await started()

        #expect(!off.menu.contains(.button("New Workspace…", .newWorkspace)))
        #expect(on.menu.contains(.button("New Workspace…", .newWorkspace)))
    }

    @Test func makingAWorkspaceListsItWithItsNameAndNoDrives() async {
        client.allowWorkspaces(true)
        client.have([Self.notes])
        let model = await started()

        let made = await model.createWorkspace(named: "  Acme ")

        #expect(made)
        #expect(client.createdWorkspaces == ["Acme"])
        #expect(model.workspaceProblem == nil)
        #expect(model.groupsByWorkspace)
        #expect(model.workspaces.map(\.name) == [nil, "Acme"])
    }

    @Test func aWorkspaceThatCantBeMadeSaysWhy() async {
        client.allowWorkspaces(true)
        client.have([Self.notes])
        let model = await started()

        let unnamed = await model.createWorkspace(named: "")
        #expect(!unnamed)
        #expect(model.workspaceProblem == .nameInvalid(.empty))
        #expect(model.workspaceProblem?.title == "Give the Workspace a name")

        client.failCreatingWorkspaces(with: .WorkspacesOff)
        let off = await model.createWorkspace(named: "Acme")
        #expect(!off)
        #expect(model.workspaceProblem == .workspacesOff)
        #expect(model.workspaceProblem?.title == "Shared Workspaces aren’t open yet")

        model.clearWorkspaceProblem()
        #expect(model.workspaceProblem == nil)
    }

    // MARK: New Drive… in a Workspace

    @Test func newDriveMakesTheDriveInTheChosenWorkspace() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        let made = await model.createDrive(named: "Plans", in: Self.acme.id)

        #expect(made)
        #expect(client.createdIn == ["org_acme"])
        #expect(model.toggledOn.contains("plans"))
    }

    @Test func newDriveInThePersonalWorkspaceNamesNoWorkspace() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        let made = await model.createDrive(named: "More", in: "user_test")

        #expect(made)
        #expect(client.createdIn == [nil])
    }

    @Test func newDriveOffersEveryWorkspaceThisMacOpens() async {
        client.belong(to: [Self.acme, Self.lab])
        client.have([Self.notes])
        let model = await started()

        #expect(model.newDriveWorkspaces.map(model.name(of:)) == ["Personal", "Acme", "Lab"])
    }

    // MARK: Add Member…

    @Test func addMemberShowsOnlyForAnAdminOfASharedWorkspace() async {
        client.have([Self.notes])
        let personalOnly = await started()
        client.belong(to: [Self.lab])
        let member = await started()
        client.belong(to: [Self.acme, Self.lab])
        let admin = await started()

        #expect(!personalOnly.menu.contains(.button("Add Member…", .addMember)))
        #expect(!member.menu.contains(.button("Add Member…", .addMember)))
        #expect(admin.menu.contains(.button("Add Member…", .addMember)))
        #expect(admin.memberWorkspaces == [Self.acme])
    }

    @Test func theShareDialogSaysTheMemberWillSeePastVersionsToo() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        let warning = model.memberWarning(for: Self.acme.id)

        #expect(warning.contains("Acme"))
        #expect(warning.contains("past versions"))
    }

    @Test func addingAMemberSendsTheirEmailAndSaysTheyWereAdded() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        let added = await model.addMember(email: " bob@example.com ", to: Self.acme.id)

        #expect(added)
        #expect(client.addedMembers.map(\.workspaceId) == ["org_acme"])
        #expect(client.addedMembers.map(\.email) == ["bob@example.com"])
        #expect(model.addedMember == "bob@example.com")
        #expect(model.memberProblem == nil)
    }

    @Test func aMemberWhoCantBeAddedSaysWhy() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        for (error, problem, title) in [
            (ClientError.AccountNotFound, WorkspaceProblem.accountNotFound,
             "No slashfs account has that email"),
            (.AccountNotSetUp, .accountNotSetUp, "They haven’t set slashfs up yet"),
            (.NotAdmin, .notAdmin, "Only the Workspace’s Admins can add Members"),
        ] {
            client.failAddingMembers(with: error)
            let added = await model.addMember(email: "bob@example.com", to: Self.acme.id)
            #expect(!added)
            #expect(model.memberProblem == problem)
            #expect(model.memberProblem?.title == title)
            #expect(model.addedMember == nil)
        }

        client.failAddingMembers(with: nil)
        let blank = await model.addMember(email: "  ", to: Self.acme.id)
        #expect(!blank)
        #expect(model.memberProblem == .emailMissing)
        #expect(client.addedMembers.isEmpty)
    }

    // MARK: Agents of shared Workspaces

    @Test func newAgentOffersOnlyTheDrivesOfWorkspacesTheAccountIsAnAdminOf() async {
        client.belong(to: [Self.acme, Self.lab])
        client.have([Self.notes, Self.plans, Self.data])
        let model = await started()

        #expect(model.agentDriveOptions.map(\.id) == ["notes", "plans"])
    }

    @Test func anAgentForDrivesOfSeveralWorkspacesSaysToPickOne() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes, Self.plans])
        client.failCreatingAgents(with: .AgentDrivesInSeveralWorkspaces)
        let model = await started()

        let made = await model.createAgent(
            named: "Bot", drives: ["notes": .readWrite, "plans": .readWrite])

        #expect(!made)
        #expect(model.agentProblem == .severalWorkspaces)
        #expect(model.agentProblem?.title == "Pick Drives of one Workspace")
    }
}

@MainActor
struct MenuModelMemberRemovalTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let toggles = MemoryToggles(["plans"])
    let notices = NoticeBox()

    static let acme = WorkspaceInfo(id: "org_acme", name: "Acme", personal: false, admin: false)
    static let plans = DriveInfo(id: "plans", name: "Plans", workspaceId: "org_acme")

    init() {
        client.belong(to: [Self.acme])
        client.have([Self.plans])
    }

    func started() async -> MenuModel {
        let notices = notices
        let model = MenuModel(
            client: client, toggles: toggles, progress: MemoryOnboarding(),
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            notify: { notices.all.append($0) },
            openURL: { _ in })
        await model.start()
        return model
    }

    @Test func aDriveUnmountedBecauseTheAccountWasRemovedSaysSoAndIsToggledOff() async throws {
        let model = await started()
        client.report("plans", .mounted, pendingBytes: 2_000_000, pending: true)
        try await waitUntil { model.mounts["plans"]?.state == .mounted }

        client.report("plans", .removed)
        try await waitUntil { !notices.all.isEmpty }

        #expect(
            notices.all == [
                Notice(
                    id: "removed-plans",
                    title: "You were removed from Acme",
                    body:
                        "Plans was unmounted from this Mac. 2 MB of changes to it weren’t uploaded, and are lost."
                )
            ])
        #expect(toggles.driveIDs.isEmpty)
    }

    @Test func aRemovalWithNothingLeftToUploadSaysOnlyThatTheDriveWasUnmounted() async throws {
        let model = await started()
        client.report("plans", .mounted)
        try await waitUntil { model.mounts["plans"]?.state == .mounted }

        client.report("plans", .removed)
        try await waitUntil { !notices.all.isEmpty }

        #expect(notices.all.map(\.body) == ["Plans was unmounted from this Mac."])
    }

    @Test func aRemovedMountIsToldOnce() async throws {
        let model = await started()
        client.report("plans", .removed)
        try await waitUntil { !notices.all.isEmpty }

        client.report("plans", .removed, pendingBytes: 1)
        try await waitUntil { model.mounts["plans"]?.pendingBytes == 1 }

        #expect(notices.all.count == 1)
    }
}
