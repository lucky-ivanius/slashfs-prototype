import Foundation
import SlashfsKit
import Testing

/// Where a model opened web pages, in order.
@MainActor
final class OpenedURLs {
    var urls: [URL] = []
}

/// Shared Workspaces in the menu and their windows (SPEC §5.8, ADR-0016, ADR-0022): Drives
/// grouped by Workspace once the account belongs to a shared one, "New Workspace…",
/// "Invite Member…" for an Admin, and the invitations waiting for the account.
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

    // MARK: Invite Member…

    @Test func inviteMemberShowsOnlyForAnAdminOfASharedWorkspace() async {
        client.have([Self.notes])
        let personalOnly = await started()
        client.belong(to: [Self.lab])
        let member = await started()
        client.belong(to: [Self.acme, Self.lab])
        let admin = await started()

        #expect(!personalOnly.menu.contains(.button("Invite Member…", .inviteMember)))
        #expect(!member.menu.contains(.button("Invite Member…", .inviteMember)))
        #expect(admin.menu.contains(.button("Invite Member…", .inviteMember)))
        #expect(admin.memberWorkspaces == [Self.acme])
    }

    @Test func theInviteWindowSaysTheMemberWillSeePastVersionsToo() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        let warning = model.memberWarning(for: Self.acme.id)

        #expect(warning.contains("Acme"))
        #expect(warning.contains("past versions"))
        #expect(warning.contains("accept"))
    }

    @Test func invitingSendsTheEmailAndSaysTheInvitationWasSent() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        let invited = await model.inviteMember(email: " bob@example.com ", to: Self.acme.id)

        #expect(invited)
        #expect(client.invitedMembers.map(\.workspaceId) == ["org_acme"])
        #expect(client.invitedMembers.map(\.email) == ["bob@example.com"])
        #expect(model.invitedMember == "bob@example.com")
        #expect(model.memberProblem == nil)
    }

    @Test func anInvitationThatCantBeSentSaysWhy() async {
        client.belong(to: [Self.acme])
        client.have([Self.notes])
        let model = await started()

        for (error, problem, title) in [
            (ClientError.NotAdmin, WorkspaceProblem.notAdmin,
             "Only the Workspace’s Admins can invite Members"),
        ] {
            client.failInvitingMembers(with: error)
            let invited = await model.inviteMember(email: "bob@example.com", to: Self.acme.id)
            #expect(!invited)
            #expect(model.memberProblem == problem)
            #expect(model.memberProblem?.title == title)
            #expect(model.invitedMember == nil)
        }

        client.failInvitingMembers(with: nil)
        let blank = await model.inviteMember(email: "  ", to: Self.acme.id)
        #expect(!blank)
        #expect(model.memberProblem == .emailMissing)
        #expect(client.invitedMembers.isEmpty)
    }

    // MARK: Invitations

    static let invitation = InvitationInfo(
        workspaceId: "org_acme", workspaceName: "Acme", invitedByName: "Alice Admin",
        invitedAt: Date(timeIntervalSince1970: 1_780_000_000),
        acceptUrl: "https://accounts.clerk.test/accept-invitation?ticket=1")

    @Test func anInvitationShowsTheWorkspacesNameAndWhoSentItWithAcceptAndDecline() async {
        client.have([Self.notes])
        client.invite([Self.invitation])
        let model = await started()

        #expect(
            model.menu.contains(
                .submenu(
                    "Invitation to Acme", subtitle: "From Alice Admin",
                    [
                        .button("Accept", .acceptInvitation("org_acme")),
                        .button("Decline", .declineInvitation("org_acme")),
                    ])))
        #expect(!titles(model).contains("Acme"))
    }

    @Test func anInvitationFromSomeoneWithNoNameSaysJustThatItIsAnInvitation() async {
        client.have([Self.notes])
        client.invite([
            InvitationInfo(
                workspaceId: "org_acme", workspaceName: "Acme", invitedByName: nil,
                invitedAt: Date(timeIntervalSince1970: 1_780_000_000), acceptUrl: nil)
        ])
        let model = await started()

        #expect(
            model.menu.contains {
                if case .submenu("Invitation to Acme", "Waiting for you to accept", _) = $0 {
                    true
                } else {
                    false
                }
            })
    }

    @Test func acceptingOpensClerksLinkAndSaysJoiningOnceClerkHasTheUserJoin() async throws {
        client.have([Self.notes])
        client.invite([Self.invitation])
        let opened = OpenedURLs()
        let model = MenuModel(
            client: client, toggles: MemoryToggles(), progress: MemoryOnboarding(),
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            acceptCheckEvery: .milliseconds(10), openURL: { opened.urls.append($0) })
        await model.start()

        let accepted = await model.acceptInvitation("org_acme")

        #expect(accepted)
        #expect(opened.urls.map(\.absoluteString) == [Self.invitation.acceptUrl])
        #expect(titles(model).contains("Invitation to Acme"), "until Clerk says they joined")

        // They accept in Clerk's pages in the browser; the menu checks again soon.
        let acme = WorkspaceInfo(id: "org_acme", name: "Acme", personal: false, admin: false)
        client.joinInClerk([acme])
        for _ in 0..<200 where !titles(model).contains("Joining Acme…") {
            try await Task.sleep(for: .milliseconds(10))
        }
        let shown = titles(model)
        #expect(!shown.contains("Invitation to Acme"))
        #expect(shown.contains("Joining Acme…"))
        #expect(shown.contains("Its Drives show once an Admin’s slashfs lets you in"))

        // An Admin's app sealed the Workspace Key, and the next listing opens it.
        client.joinInClerk([])
        client.belong(to: [acme])
        client.have([Self.notes, Self.plans])
        await model.refresh()

        #expect(!titles(model).contains("Joining Acme…"))
        #expect(titles(model).contains("Plans"))
    }

    @Test func decliningMakesTheInvitationGo() async {
        client.have([Self.notes])
        client.invite([Self.invitation])
        let model = await started()

        let declined = await model.declineInvitation("org_acme")

        #expect(declined)
        #expect(client.declinedInvitations == ["org_acme"])
        #expect(!titles(model).contains("Invitation to Acme"))
        #expect(!titles(model).contains("Joining Acme…"))
    }

    @Test func anInvitationWithNoLinkSaysToAcceptItFromClerksEmail() async {
        client.have([Self.notes])
        client.invite([
            InvitationInfo(
                workspaceId: "org_acme", workspaceName: "Acme", invitedByName: nil,
                invitedAt: Date(timeIntervalSince1970: 1_780_000_000), acceptUrl: nil)
        ])
        let model = await started()

        let accepted = await model.acceptInvitation("org_acme")

        #expect(!accepted)
        #expect(model.problem == .invitationLinkMissing(workspace: "Acme"))
        #expect(titles(model).contains("Accept the invitation to Acme from its email"))
    }

    @Test func theMenuListsTheDrivesAgainEveryFewMinutesSoNewInvitationsShow() async throws {
        client.have([Self.notes])
        let model = MenuModel(
            client: client, toggles: MemoryToggles(), progress: MemoryOnboarding(),
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            refreshEvery: .milliseconds(20), openURL: { _ in })
        await model.start()
        let lists = client.driveLists

        client.invite([Self.invitation])
        for _ in 0..<200 where !titles(model).contains("Invitation to Acme") {
            try await Task.sleep(for: .milliseconds(10))
        }

        #expect(client.driveLists > lists)
        #expect(titles(model).contains("Invitation to Acme"))
        #expect(model.drives != .listing)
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
