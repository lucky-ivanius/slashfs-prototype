import Foundation
import SlashfsKit
import Testing

/// loginwindow's Quit Apple Event carries one of six reasons, which map to three requests
/// (SPEC §5.7).
struct LogoutRequestTests {
    @Test(arguments: [
        ("logo", LogoutRequest.logOut), ("rlgo", .logOut),
        ("rrst", .restart), ("rest", .restart),
        ("rsdn", .shutDown), ("shut", .shutDown),
    ])
    func eachLoginwindowReasonIsARequest(reason: String, request: LogoutRequest) {
        #expect(LogoutRequest(reason: fourCharCode(reason)) == request)
    }

    @Test func anyOtherReasonIsNoRequest() {
        #expect(LogoutRequest(reason: fourCharCode("quia")) == nil)
        #expect(LogoutRequest(reason: 0) == nil)
    }
}

/// While anything is Pending, the app stops a logout, restart or shutdown, and waits with
/// no time limit until every Drive has uploaded what it had left (SPEC §5.7, §5.8).
@MainActor
struct MenuModelLogoutTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let toggles = MemoryToggles(["work", "photos"])

    static let work = DriveInfo(id: "work", name: "Work")
    static let photos = DriveInfo(id: "photos", name: "Photos")

    init() {
        client.have([Self.work, Self.photos])
    }

    /// A signed-in model with both Drives mounted and nothing left to upload.
    func uploaded() async throws -> MenuModel {
        let model = MenuModel(
            client: client, toggles: toggles, progress: MemoryOnboarding(),
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            openURL: { _ in })
        await model.start()
        client.report("work", .writable)
        client.report("photos", .writable)
        try await waitUntil { model.mounts.count == 2 }
        return model
    }

    /// A signed-in model with Work uploading 12.4 MB and Photos all uploaded.
    func uploading() async throws -> MenuModel {
        let model = try await uploaded()
        client.report("work", .writable, pendingBytes: 12_400_000, pending: true)
        try await waitUntil { model.showsBadge }
        return model
    }

    // MARK: Nothing left to upload

    @Test func aLogoutWithNothingLeftToUploadGoesOnAndQuitsByTheDeadline() async throws {
        let model = try await uploaded()

        #expect(model.answer(.logOut) == .goOn)
        await model.quit()

        #expect(client.deadlines == [45])
        #expect(client.calls == ["giveUpPendingAfter", "unmountAll"])
        #expect(model.isQuitting)
        #expect(model.uploadWaitWindowRequests == 0)
    }

    // MARK: Stopping the request

    /// What the wait shows for each request.
    nonisolated struct Words: Sendable, CustomTestStringConvertible {
        let request: LogoutRequest
        let title: String
        let lead: String
        let button: String
        let menuLine: String
        let warningTitle: String
        let confirm: String

        var testDescription: String { "\(request)" }
    }

    nonisolated static let words = [
        Words(
            request: .logOut, title: "Uploading before logging out",
            lead: "Your Mac logs out once every Drive has uploaded its changes.",
            button: "Log Out Anyway…", menuLine: "Logging out once everything is uploaded…",
            warningTitle: "Log out without uploading?", confirm: "Log Out Anyway"),
        Words(
            request: .restart, title: "Uploading before restarting",
            lead: "Your Mac restarts once every Drive has uploaded its changes.",
            button: "Restart Anyway…", menuLine: "Restarting once everything is uploaded…",
            warningTitle: "Restart without uploading?", confirm: "Restart Anyway"),
        Words(
            request: .shutDown, title: "Uploading before shutting down",
            lead: "Your Mac shuts down once every Drive has uploaded its changes.",
            button: "Shut Down Anyway…", menuLine: "Shutting down once everything is uploaded…",
            warningTitle: "Shut down without uploading?", confirm: "Shut Down Anyway"),
    ]

    @Test(arguments: words)
    func aRequestWhileUploadingIsStoppedAndWaitsWithNoTimeLimit(_ words: Words) async throws {
        let model = try await uploading()
        client.holdUnmountingAll()

        #expect(model.answer(words.request) == .stop)
        try await waitUntil { client.isUnmountingAll }

        #expect(client.deadlines.isEmpty)
        #expect(model.uploadWaitWindowRequests == 1)
        #expect(model.uploadWaitTitle == words.title)
        #expect(model.uploadWaitLead == words.lead)
        #expect(model.leaveAnywayButton == words.button)
        #expect(model.menu.contains(.button(words.menuLine, .showUploadWait)))
        #expect(
            model.leaveAnywayWarning
                == Warning(
                    title: words.warningTitle,
                    message: "12.4 MB of changes on Work haven’t been uploaded. They’ll be lost, and this can’t be undone.",
                    confirm: words.confirm, cancel: "Keep Waiting"))

        client.letUnmountingAllFinish()
        await model.quit()
        #expect(model.uploadWait == nil)
        #expect(client.calls == ["unmountAll"])
    }

    @Test func aSecondRequestJoinsTheWaitAndWordsItAfterItself() async throws {
        let model = try await uploading()
        client.holdUnmountingAll()
        #expect(model.answer(.logOut) == .stop)
        try await waitUntil { client.isUnmountingAll }

        #expect(model.answer(.restart) == .stop)

        #expect(model.uploadWaitTitle == "Uploading before restarting")
        #expect(model.uploadWaitWindowRequests == 1)
        client.letUnmountingAllFinish()
        await model.quit()
        #expect(client.unmountAlls == 1)
        #expect(client.deadlines.isEmpty)
    }

    @Test func tryAgainOnceEverythingIsUploadedLetsTheRequestGoOn() async throws {
        let model = try await uploading()
        client.holdUnmountingAll()
        #expect(model.answer(.logOut) == .stop)
        try await waitUntil { client.isUnmountingAll }

        client.report("work", .unmounting)
        try await waitUntil { !model.showsBadge }

        #expect(model.answer(.logOut) == .goOn)
        client.letUnmountingAllFinish()
        await model.quit()
        #expect(client.unmountAlls == 1)
    }

    // MARK: Going on anyway

    @Test func logOutAnywayGivesUpOnWhatIsLeftWithinMomentsEvenOffline() async throws {
        let model = try await uploading()
        client.holdUnmountingAll()
        // Offline, letting go of the Writer Leases waits for a Coordinator it can't reach.
        client.holdUnmountingAllAfterDiscarding()
        #expect(model.answer(.logOut) == .stop)
        try await waitUntil { client.isUnmountingAll }
        let start = ContinuousClock.now

        model.leaveAnyway()
        await model.quit()

        #expect(ContinuousClock.now - start < MenuModel.discardGrace + .seconds(1))
        #expect(client.calls == ["unmountAll", "discardPending"])
        #expect(model.uploadWait == nil)
        client.letUnmountingAllFinish()
    }

    // MARK: SIGTERM

    @Test func aSIGTERMDuringAStoppedWaitGivesTheDrivesTheDeadlineAndKeepsTheWords() async throws {
        let model = try await uploading()
        client.holdUnmountingAll()
        #expect(model.answer(.shutDown) == .stop)
        try await waitUntil { client.isUnmountingAll }

        let quitting = Task { await model.quit(within: MenuModel.quitDeadline) }
        try await waitUntil { client.deadlines == [45] }

        #expect(model.uploadWaitTitle == "Uploading before shutting down")
        client.letUnmountingAllFinish()
        await quitting.value
        #expect(client.unmountAlls == 1)
    }

    // MARK: Joining other waits

    @Test func aLogoutDuringAQuitWaitTakesOverTheWords() async throws {
        let model = try await uploading()
        client.holdUnmountingAll()
        let quitting = Task { await model.quit() }
        try await waitUntil { client.isUnmountingAll }

        #expect(model.answer(.logOut) == .stop)

        #expect(model.uploadWaitTitle == "Uploading before logging out")
        #expect(model.menu.contains(.button("Logging out once everything is uploaded…", .showUploadWait)))
        client.letUnmountingAllFinish()
        await quitting.value
        #expect(client.unmountAlls == 1)
    }

    @Test func aQuitDuringALogoutWaitKeepsItsWords() async throws {
        let model = try await uploading()
        client.holdUnmountingAll()
        #expect(model.answer(.restart) == .stop)
        try await waitUntil { client.isUnmountingAll }

        let quitting = Task { await model.quit() }
        try await Task.sleep(for: .milliseconds(20))

        #expect(model.uploadWaitTitle == "Uploading before restarting")
        #expect(model.leaveAnywayButton == "Restart Anyway…")
        client.letUnmountingAllFinish()
        await quitting.value
        #expect(client.unmountAlls == 1)
    }

    @Test func aLogoutDuringASignOutWaitSignsOutThenQuits() async throws {
        let model = try await uploading()
        client.holdUnmountingAll()
        let signingOut = Task { await model.signOut() }
        try await waitUntil { client.isUnmountingAll }

        #expect(model.answer(.logOut) == .stop)

        #expect(model.uploadWaitTitle == "Uploading before logging out")
        client.letUnmountingAllFinish()
        await model.quit()
        await signingOut.value
        #expect(client.calls == ["unmountAll", "signOut"])
        #expect(model.isQuitting)
        #expect(client.mounts.count == 2, "nothing mounts again after signing out")
    }

    // MARK: The Dock icon

    @Test func theDockIconShowsWhileAnythingIsNotYetUploadedAndGoesOnceTheWaitEnds() async throws {
        let model = try await uploaded()
        #expect(!model.needsDockIcon)

        client.report("work", .writable, pendingBytes: 5, pending: true)
        try await waitUntil { model.needsDockIcon }
        client.holdUnmountingAll()
        #expect(model.answer(.logOut) == .stop)
        try await waitUntil { client.isUnmountingAll }
        #expect(model.needsDockIcon)

        client.letUnmountingAllFinish()
        await model.quit()
        #expect(!model.needsDockIcon)
    }
}

/// The reason code a four-character string spells, as an Apple Event carries it.
func fourCharCode(_ code: String) -> OSType {
    code.utf8.reduce(0) { $0 << 8 | OSType($1) }
}
