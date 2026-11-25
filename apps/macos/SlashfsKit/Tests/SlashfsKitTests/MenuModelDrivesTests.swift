import Foundation
import SlashfsKit
import Testing

@MainActor
struct MenuModelDrivesTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let toggles = MemoryToggles()
    let opened = OpenedPages()

    static let work = DriveInfo(id: "work", name: "Work")
    static let photos = DriveInfo(id: "photos", name: "Photos")
    /// 10:41 in the time zone the tests format in.
    static let tenFortyOne = ISO8601DateFormatter().date(from: "2026-11-02T10:41:00Z")!

    init() {
        client.have([Self.work, Self.photos])
    }

    func model(toggles: MemoryToggles? = nil) -> MenuModel {
        MenuModel(
            client: client, toggles: toggles ?? self.toggles, progress: MemoryOnboarding(),
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            openURL: opened.open)
    }

    func started(toggles: MemoryToggles? = nil) async -> MenuModel {
        let model = model(toggles: toggles)
        await model.start()
        return model
    }

    /// The submenu of the Drive called `name`, as the menu shows it.
    func submenu(_ name: String, in model: MenuModel) -> (subtitle: String, [MenuEntry])? {
        for case .submenu(name, let subtitle, let entries) in model.menu {
            return (subtitle, entries)
        }
        return nil
    }

    // MARK: The list

    @Test func aSignedInMacListsEveryDriveByNameWithItsStateAndTheAccount() async throws {
        let model = await started()

        #expect(
            model.menu == [
                .label("All changes uploaded"),
                .divider,
                .submenu(
                    "Photos", subtitle: "Not mounted",
                    [
                        .label("Open in Finder"),
                        .toggle("Mounted", isOn: false, .setMounted("photos", true)),
                    ]),
                .submenu(
                    "Work", subtitle: "Not mounted",
                    [
                        .label("Open in Finder"),
                        .toggle("Mounted", isOn: false, .setMounted("work", true)),
                    ]),
                .button("New Drive…", .newDrive),
                .button("Agents…", .showAgents),
                .divider,
                .label("Ada Lovelace"),
                .button("Sign Out", .signOut),
            ])
    }

    @Test func anAccountWithNoDrivesSaysSo() async {
        client.have([])

        let model = await started()

        #expect(model.menu.contains(.label("No Drives yet")))
    }

    @Test func aMacWithoutTheMasterKeySaysHowManyDrivesNeedTheRecoveryKey() async {
        client.have([], unopened: 2)

        let model = await started()

        #expect(model.menu.contains(.label("2 Drives need your Recovery Key")))
        #expect(!model.menu.contains(.label("No Drives yet")))
    }

    @Test func drivesThatCantBeListedSayWhy() async {
        client.failListingDrives(with: .Failed(detail: "the Coordinator is down"))

        let model = await started()

        #expect(
            model.menu.contains(.label("slashfs couldn't list your Drives"))
                && model.menu.contains(.label("the Coordinator is down")))
    }

    // MARK: Toggles

    @Test func togglingADriveOnMountsItAndRemembersIt() async throws {
        let model = await started()

        await model.setMounted("work", true)
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Mounting…" }

        #expect(client.mounts == ["work"])
        #expect(toggles.driveIDs == ["work"])
        client.report("work", .mounted)
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Mounted" }
        #expect(
            submenu("Work", in: model)?.1 == [
                .button("Open in Finder", .openInFinder("work")),
                .toggle("Mounted", isOn: true, .setMounted("work", false)),
            ])
    }

    @Test func togglingADriveOffUnmountsItAndForgetsIt() async throws {
        let model = await started(toggles: MemoryToggles(["work"]))

        await model.setMounted("work", false)

        #expect(client.unmounts == ["work"])
        #expect(toggles.driveIDs.isEmpty)
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Not mounted" }
    }

    @Test func theToggledDrivesMountAgainAtTheNextLaunch() async {
        let kept = MemoryToggles()
        await started(toggles: kept).setMounted("work", true)
        let relaunched = FakeClient(account: Account(name: "Ada Lovelace"))
        relaunched.have([Self.work, Self.photos])

        await MenuModel(client: relaunched, toggles: kept, progress: MemoryOnboarding(), openURL: { _ in }).start()

        #expect(relaunched.mounts == ["work"])
    }

    @Test func aDriveThatWontUnmountStaysToggledOnAndSaysWhy() async throws {
        let toggles = MemoryToggles(["work"])
        let model = await started(toggles: toggles)
        client.report("work", .mounted)
        client.failUnmounting("work", with: .Failed(detail: "umount failed: Resource busy"))

        await model.setMounted("work", false)

        #expect(toggles.driveIDs == ["work"])
        #expect(model.menu.prefix(2) == [
            .label("Couldn't unmount Work"), .label("umount failed: Resource busy"),
        ])
        #expect(
            submenu("Work", in: model)?.1.last
                == .toggle("Mounted", isOn: true, .setMounted("work", false)))
    }

    @Test func aDriveThatCantMountSaysWhyInItsSubmenu() async {
        client.failMounting("work", with: .Failed(detail: "this Drive is not one of your Drives"))

        let model = await started(toggles: MemoryToggles(["work"]))

        #expect(submenu("Work", in: model)?.subtitle == "Couldn't mount")
        #expect(submenu("Work", in: model)?.1.first == .label("this Drive is not one of your Drives"))
    }

    @Test func aMountThatFailsLaterSaysWhyAndStaysToggledOn() async throws {
        let toggles = MemoryToggles(["work"])
        let model = await started(toggles: toggles)

        client.report("work", .failed(detail: "/Users/ada/slashfs/Work is not empty"))
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Couldn't mount" }

        #expect(submenu("Work", in: model)?.1.first == .label("/Users/ada/slashfs/Work is not empty"))
        #expect(toggles.driveIDs == ["work"])
    }

    @Test func aDriveEjectedInFinderIsToggledOff() async throws {
        let toggles = MemoryToggles(["work"])
        let model = await started(toggles: toggles)
        client.report("work", .mounted)
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Mounted" }

        client.report("work", .unmounted)
        try await waitUntil { toggles.driveIDs.isEmpty }

        #expect(
            submenu("Work", in: model)?.1.last
                == .toggle("Mounted", isOn: false, .setMounted("work", true)))
    }

    @Test func aDriveStillUploadingAfterItsUnmountCantBeToggledYet() async throws {
        let model = await started(toggles: MemoryToggles(["work"]))

        client.report("work", .unmounting, pendingBytes: 12_400_000, pending: true)
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Not mounted · Uploading 12.4 MB…" }

        #expect(submenu("Work", in: model)?.1.last == .toggle("Mounted", isOn: true, nil))
    }

    // MARK: Finder

    @Test func openInFinderOpensTheMountedDrive() async throws {
        let model = await started(toggles: MemoryToggles(["work"]))
        client.report("work", .mounted)
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Mounted" }

        model.openInFinder("work")

        #expect(opened.urls == [URL(filePath: "/Users/ada/slashfs/work", directoryHint: .isDirectory)])
    }

    // MARK: Upload status

    @Test func whileAnythingIsNotYetUploadedTheTopLineSaysUploadingAndTheIconHasABadge()
        async throws
    {
        let model = await started(toggles: MemoryToggles(["work"]))

        client.report("work", .mounted, pendingBytes: 12_400_000, pending: true)
        try await waitUntil { model.showsBadge }

        #expect(model.menu.first == .label("Uploading 12.4 MB…"))
        #expect(submenu("Work", in: model)?.subtitle == "12.4 MB not yet uploaded")

        client.report("work", .mounted, lastCommitAt: Self.tenFortyOne)
        try await waitUntil { !model.showsBadge }

        #expect(model.menu.first == .label("All changes uploaded · 10:41"))
        #expect(submenu("Work", in: model)?.subtitle == "Last uploaded 10:41")
    }

    @Test func changesWithNoFileContentStillShowAsUploading() async throws {
        let model = await started(toggles: MemoryToggles(["work"]))

        client.report("work", .mounted, pending: true)
        try await waitUntil { model.showsBadge }

        #expect(model.menu.first == .label("Uploading changes…"))
        #expect(submenu("Work", in: model)?.subtitle == "Changes not yet uploaded")
    }

    @Test func theTopLineAddsUpEveryDrive() async throws {
        let model = await started(toggles: MemoryToggles(["work", "photos"]))

        client.report("work", .mounted, pendingBytes: 2_000_000, pending: true)
        client.report("photos", .unmounting, pendingBytes: 1_000_000, pending: true)
        try await waitUntil { model.menu.first == .label("Uploading 3 MB…") }
    }

    // MARK: Two Macs

    @Test func aDriveAnotherMacAlsoWritesToJustShowsAsMounted() async throws {
        let model = await started(toggles: MemoryToggles(["work"]))

        // Another Mac writing to Work changes nothing on this Mac's mount.
        client.report("work", .mounted, lastCommitAt: Self.tenFortyOne)
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Last uploaded 10:41" }

        #expect(
            submenu("Work", in: model)?.1 == [
                .button("Open in Finder", .openInFinder("work")),
                .toggle("Mounted", isOn: true, .setMounted("work", false)),
            ])
        let words = model.menu.flatMap(\.words).joined(separator: "\n").lowercased()
        for banned in ["read-only", "writable"] {
            #expect(!words.contains(banned), "the menu says \(banned):\n\(words)")
        }
    }

    // MARK: Quit and Sign Out

    @Test func quitUnmountsEveryDriveAndKeepsTheToggles() async throws {
        let toggles = MemoryToggles(["work"])
        let model = await started(toggles: toggles)
        client.report("work", .mounted)
        try await waitUntil { submenu("Work", in: model)?.subtitle == "Mounted" }

        client.holdUnmountingAll()
        let quitting = Task { await model.quit() }
        try await waitUntil { client.isUnmountingAll }

        #expect(model.menu.contains(.button("Quitting once everything is uploaded…", .showUploadWait)))
        #expect(submenu("Work", in: model)?.1.last == .toggle("Mounted", isOn: true, nil))
        client.letUnmountingAllFinish()
        await quitting.value
        #expect(client.unmountAlls == 1)
        #expect(toggles.driveIDs == ["work"])
    }

    @Test func signOutUnmountsEveryDriveBeforeDeletingTheSession() async throws {
        let toggles = MemoryToggles(["work"])
        let model = await started(toggles: toggles)
        client.report("work", .mounted)

        await model.signOut()
        try await Task.sleep(for: .milliseconds(20))

        #expect(client.calls == ["unmountAll", "signOut"])
        #expect(toggles.driveIDs == ["work"])
        #expect(model.menu == [.button("Sign In…", .signIn)])
    }

    @Test func noDriveMountsWhileSignOutUnmountsThemAll() async throws {
        let model = await started(toggles: MemoryToggles(["work"]))
        client.report("work", .mounted)
        client.holdUnmountingAll()
        let signingOut = Task { await model.signOut() }
        try await waitUntil { client.isUnmountingAll }

        await model.setMounted("photos", true)

        #expect(submenu("Photos", in: model)?.1.last == .toggle("Mounted", isOn: false, nil))
        client.letUnmountingAllFinish()
        await signingOut.value
        #expect(client.mounts == ["work"])
    }

    @Test func theIconSaysWhenItIsUploading() async throws {
        let model = await started(toggles: MemoryToggles(["work"]))
        #expect(model.iconDescription == "slashfs")

        client.report("work", .mounted, pendingBytes: 5, pending: true)

        try await waitUntil { model.iconDescription == "slashfs, uploading" }
    }

    @Test func signingInMountsTheToggledDrives() async throws {
        let client = FakeClient()
        client.have([Self.work])
        let model = MenuModel(
            client: client, toggles: MemoryToggles(["work"]), progress: MemoryOnboarding(), format: .current,
            openURL: { _ in })
        await model.start()

        let signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isWaitingForBrowser }
        client.browserComesBack(with: .success(Account(name: "Ada Lovelace")))
        await signingIn.value

        #expect(client.mounts == ["work"])
    }

    // MARK: Wording

    nonisolated static let everyState: [MountState] = [
        .mounting, .mounted, .unmounting, .unmounted, .failed(detail: "the mount failed"),
    ]

    @Test(arguments: everyState, [false, true])
    func theMenuSaysUploadedAndNeverSavedCommitOrPending(state: MountState, pending: Bool)
        async throws
    {
        let model = await started(toggles: MemoryToggles(["work"]))
        client.report(
            "work", state, pendingBytes: pending ? 1_000 : 0, pending: pending,
            lastCommitAt: Self.tenFortyOne)
        try await waitUntil { model.showsBadge == pending }
        try await Task.sleep(for: .milliseconds(20))

        let words = model.menu.flatMap(\.words).joined(separator: "\n").lowercased()

        #expect(words.contains("uploaded") || words.contains("uploading"))
        for banned in ["saved", "save", "commit", "pending", "writer lease", "writable", "read-only"] {
            #expect(!words.contains(banned), "the menu says \(banned):\n\(words)")
        }
    }
}

extension MenuEntry {
    /// Every word this entry shows, its submenu's included.
    var words: [String] {
        switch self {
        case .label(let text), .button(let text, _), .toggle(let text, _, _): [text]
        case .submenu(let title, let subtitle, let entries): [title, subtitle] + entries.flatMap(\.words)
        case .divider: []
        }
    }
}
