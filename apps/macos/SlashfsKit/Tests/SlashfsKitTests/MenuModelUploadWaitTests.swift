import Foundation
import SlashfsKit
import Testing

/// Quit, Sign Out and Remove This Mac unmount every Drive and wait, in one window, until
/// each has uploaded what it had left (SPEC §5.8).
@MainActor
struct MenuModelUploadWaitTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let toggles = MemoryToggles(["work", "photos"])
    let progress = MemoryOnboarding()

    static let work = DriveInfo(id: "work", name: "Work")
    static let photos = DriveInfo(id: "photos", name: "Photos")

    init() {
        client.have([Self.work, Self.photos])
    }

    /// A signed-in model with Work uploading 12.4 MB and Photos all uploaded.
    func uploading() async throws -> MenuModel {
        let model = MenuModel(
            client: client, toggles: toggles, progress: progress,
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            openURL: { _ in })
        await model.start()
        client.report("work", .writable, pendingBytes: 12_400_000, pending: true)
        client.report("photos", .writable)
        try await waitUntil { model.showsBadge }
        return model
    }

    /// Starts `leaving`, held until the test lets the Drives finish unmounting.
    func waiting(_ leaving: @escaping @MainActor () async -> Void) async throws -> Task<Void, Never> {
        client.holdUnmountingAll()
        let task = Task { await leaving() }
        try await waitUntil { client.isUnmountingAll }
        return task
    }

    // MARK: The wait window

    @Test func quittingWithNothingLeftToUploadNeverShowsTheWaitWindow() async throws {
        let model = try await uploading()
        client.report("work", .writable)
        try await waitUntil { !model.showsBadge }

        await model.quit()

        #expect(client.unmountAlls == 1)
        #expect(model.uploadWaitWindowRequests == 0)
        #expect(model.uploadWait == nil)
    }

    @Test func quittingWhileUploadingShowsWhatEachDriveHasLeftUntilItIsUploaded() async throws {
        let model = try await uploading()

        let quitting = try await waiting { await model.quit() }

        #expect(model.uploadWaitWindowRequests == 1)
        #expect(model.uploadWaitTitle == "Uploading before quitting")
        #expect(model.uploadWaitLead == "slashfs quits by itself once every Drive has uploaded its changes.")
        #expect(model.leaveAnywayButton == "Quit Anyway…")
        #expect(
            model.uploadWaitRows == [
                UploadWaitRow(id: "photos", name: "Photos", detail: "Unmounting…", state: .uploading),
                UploadWaitRow(id: "work", name: "Work", detail: "12.4 MB left to upload", state: .uploading),
            ])

        client.report("photos", .unmounted)
        client.report("work", .unmounting, pending: true)
        try await waitUntil { model.uploadWaitRows.first?.state == .uploaded }
        #expect(
            model.uploadWaitRows == [
                UploadWaitRow(id: "photos", name: "Photos", detail: "Nothing left to upload", state: .uploaded),
                UploadWaitRow(id: "work", name: "Work", detail: "Uploading changes…", state: .uploading),
            ])

        client.letUnmountingAllFinish()
        await quitting.value
        // The window closes by itself, and the app quits.
        #expect(model.uploadWait == nil)
        #expect(model.isQuitting)
    }

    @Test func aDriveWhoseChangesCantBeUploadedSaysSo() async throws {
        let model = try await uploading()
        let quitting = try await waiting { await model.quit() }

        client.report("work", .failed(detail: "another Mac took the Writer Lease"), pendingBytes: 5)

        try await waitUntil { model.uploadWaitRows.last?.state == .notUploaded }
        #expect(model.uploadWaitRows.last?.detail == "Couldn’t upload its changes")
        client.letUnmountingAllFinish()
        await quitting.value
    }

    @Test func theWaitWindowOpensOnceAnUploadBeginsDuringTheWait() async throws {
        let model = try await uploading()
        client.report("work", .writable)
        try await waitUntil { !model.showsBadge }
        let quitting = try await waiting { await model.quit() }
        #expect(model.uploadWaitWindowRequests == 0)

        // Unmounting hands the Drive the writes the Mac still held, and it uploads them.
        client.report("work", .unmounting, pendingBytes: 5, pending: true)
        try await waitUntil { model.uploadWaitWindowRequests == 1 }
        client.report("work", .unmounting, pendingBytes: 3, pending: true)
        try await waitUntil { model.uploadWaitRows.last?.detail == "3 bytes left to upload" }

        #expect(model.uploadWaitWindowRequests == 1)
        client.letUnmountingAllFinish()
        await quitting.value
    }

    @Test func theMenuSaysItQuitsOnceEverythingIsUploadedAndReopensTheWindow() async throws {
        let model = try await uploading()
        let quitting = try await waiting { await model.quit() }

        #expect(model.menu.contains(.button("Quitting once everything is uploaded…", .showUploadWait)))
        model.showUploadWait()

        #expect(model.uploadWaitWindowRequests == 2)
        client.letUnmountingAllFinish()
        await quitting.value
    }

    // MARK: Leaving anyway

    @Test func quitAnywayWarnsWhatIsLostThenGivesUpOnIt() async throws {
        let model = try await uploading()
        let quitting = try await waiting { await model.quit() }

        #expect(
            model.leaveAnywayWarning
                == Warning(
                    title: "Quit without uploading?",
                    message: "12.4 MB of changes on Work haven’t been uploaded. They’ll be lost, and this can’t be undone.",
                    confirm: "Quit Anyway", cancel: "Keep Waiting"))

        model.leaveAnyway()
        await quitting.value

        #expect(client.calls == ["unmountAll", "discardPending"])
        #expect(model.uploadWait == nil)
        #expect(model.isQuitting)
    }

    @Test func quitAnywayQuitsWithinMomentsEvenWhileTheClientStillLetsGo() async throws {
        let model = try await uploading()
        client.holdUnmountingAllAfterDiscarding()
        let quitting = try await waiting { await model.quit() }
        let start = ContinuousClock.now

        model.leaveAnyway()
        await quitting.value

        #expect(ContinuousClock.now - start < MenuModel.discardGrace + .seconds(1))
        #expect(model.uploadWait == nil)
        client.letUnmountingAllFinish()
    }

    @Test func theWarningNamesEveryDriveWithChangesLeft() async throws {
        let model = try await uploading()
        client.report("photos", .writable, pending: true)
        let quitting = try await waiting { await model.quit() }

        #expect(
            model.leaveAnywayWarning?.message
                == "12.4 MB of changes on Photos and Work haven’t been uploaded. They’ll be lost, and this can’t be undone.")

        client.report("work", .unmounting, pending: true)
        try await waitUntil { model.uploadWaitRows.last?.detail == "Uploading changes…" }
        #expect(
            model.leaveAnywayWarning?.message
                == "Changes on Photos and Work haven’t been uploaded. They’ll be lost, and this can’t be undone.")
        client.letUnmountingAllFinish()
        await quitting.value
    }

    @Test func signOutAnywayWarnsThenSignsOutWithoutWaiting() async throws {
        let model = try await uploading()
        let signingOut = try await waiting { await model.signOut() }

        #expect(model.uploadWaitTitle == "Uploading before signing out")
        #expect(model.uploadWaitLead == "slashfs signs you out by itself once every Drive has uploaded its changes.")
        #expect(model.leaveAnywayButton == "Sign Out Anyway…")
        #expect(model.menu.contains(.button("Signing out once everything is uploaded…", .showUploadWait)))
        #expect(
            model.leaveAnywayWarning
                == Warning(
                    title: "Sign out without uploading?",
                    message: "12.4 MB of changes on Work haven’t been uploaded. They’ll be lost, and this can’t be undone.",
                    confirm: "Sign Out Anyway", cancel: "Keep Waiting"))

        model.leaveAnyway()
        await signingOut.value

        #expect(client.calls == ["unmountAll", "discardPending", "signOut"])
        #expect(model.menu == [.button("Sign In…", .signIn)])
        #expect(model.uploadWait == nil)
    }

    @Test func leavingAnywayTwiceGivesUpOnce() async throws {
        let model = try await uploading()
        let quitting = try await waiting { await model.quit() }

        model.leaveAnyway()
        model.leaveAnyway()
        await quitting.value

        #expect(client.discards == 1)
    }

    @Test func quittingWhileSigningOutQuitsOnceSignedOut() async throws {
        let model = try await uploading()
        let signingOut = try await waiting { await model.signOut() }

        let quitting = Task { await model.quit() }
        try await waitUntil { model.uploadWait?.reason == .quit }

        #expect(model.uploadWaitTitle == "Uploading before quitting")
        client.letUnmountingAllFinish()
        await quitting.value
        #expect(client.calls == ["unmountAll", "signOut"])
        await signingOut.value
    }

    @Test func quittingWhileASignOutFailsMountsNothingAgain() async throws {
        client.failSigningOut(with: .Failed(detail: "deleting the sign-in session from the Keychain"))
        let model = try await uploading()
        let signingOut = try await waiting { await model.signOut() }
        let quitting = Task { await model.quit() }
        try await waitUntil { model.uploadWait?.reason == .quit }
        let mountsBefore = client.mounts

        client.letUnmountingAllFinish()
        await quitting.value
        await signingOut.value

        #expect(client.mounts == mountsBefore)
        #expect(model.isQuitting)
    }

    // MARK: Sign Out

    @Test func signingBackInAfterSignOutOpensTheDrivesWithNoRecoveryPhrase() async throws {
        let model = try await uploading()
        await model.signOut()
        #expect(client.keptPhrase == FakeClient.phrase)

        let signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isWaitingForBrowser }
        client.browserComesBack(with: .success(Account(name: "Ada Lovelace")))
        await signingIn.value

        #expect(model.onboarding == nil)
        #expect(model.drives == .listed(DriveList(drives: [Self.work, Self.photos], unopened: 0)))
        #expect(client.mounts.sorted() == ["photos", "photos", "work", "work"])
    }

    // MARK: Remove This Mac

    @Test func removeThisMacWarnsThatTheRecoveryPhraseIsNeededToComeBack() async throws {
        let model = try await uploading()

        #expect(model.canRemoveThisMac)
        #expect(
            model.removeThisMacWarning
                == Warning(
                    title: "Remove this Mac from slashfs?",
                    message: "slashfs signs out and deletes your Master Key from this Mac. To open your Drives here again, you’ll need your Recovery Phrase.",
                    confirm: "Remove This Mac", cancel: "Cancel"))
    }

    @Test func removingThisMacWaitsForUploadsThenDeletesTheMasterKeyAndSetupAsksForThePhrase() async throws {
        let model = try await uploading()

        let removing = try await waiting { await model.removeThisMac() }
        #expect(model.uploadWaitTitle == "Uploading before removing this Mac")
        #expect(model.leaveAnywayButton == "Remove Anyway…")
        #expect(model.leaveAnywayWarning?.title == "Remove this Mac without uploading?")
        #expect(model.leaveAnywayWarning?.confirm == "Remove Anyway")
        #expect(!model.canRemoveThisMac)
        client.letUnmountingAllFinish()
        await removing.value

        #expect(client.calls == ["unmountAll", "removeDevice"])
        #expect(client.keptPhrase == nil)
        #expect(toggles.driveIDs.isEmpty)
        #expect(model.menu == [.button("Sign In…", .signIn)])

        let signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isWaitingForBrowser }
        client.browserComesBack(with: .success(Account(name: "Ada Lovelace")))
        await signingIn.value
        #expect(model.onboarding == .choose)
        #expect(model.menu.contains(.label("2 Drives need your Recovery Phrase")))
        model.chooseRecover()
        #expect(model.onboarding == .enterPhrase)
    }

    @Test func removingThisMacMidSetupForgetsHowFarSetupWent() async throws {
        let model = try await uploading()
        progress.progress = .explainingPrompt(driveIDs: ["work"])

        await model.removeThisMac()

        #expect(progress.progress == nil)
        #expect(model.onboarding == .signIn)
    }

    @Test func aMacSignedOutCanStillBeRemoved() async throws {
        let model = try await uploading()
        await model.signOut()

        await model.removeThisMac()

        #expect(client.calls == ["unmountAll", "signOut", "unmountAll", "removeDevice"])
        #expect(client.keptPhrase == nil)
    }

    @Test func aFailedRemovalStaysSignedInAndSaysWhy() async throws {
        client.failRemovingTheDevice(with: .Failed(detail: "deleting the Master Key from the Keychain"))
        let model = try await uploading()

        await model.removeThisMac()

        #expect(model.problem == .removeThisMacFailed("deleting the Master Key from the Keychain"))
        #expect(model.removeThisMacProblemLines == [
            "Couldn't remove this Mac", "deleting the Master Key from the Keychain",
        ])
        #expect(model.menu.prefix(2) == [
            .label("Couldn't remove this Mac"), .label("deleting the Master Key from the Keychain"),
        ])
        #expect(model.menu.suffix(2) == [.label("Ada Lovelace"), .button("Sign Out", .signOut)])
        #expect(toggles.driveIDs == ["work", "photos"])
        #expect(model.canRemoveThisMac)
    }

    @Test func settingsSaysWhoThisMacIsSignedInAs() async throws {
        let model = try await uploading()
        #expect(model.thisMacLine == "Signed in as Ada Lovelace")

        await model.removeThisMac()

        #expect(model.thisMacLine == "Not signed in")
    }

    @Test func aboutShowsTheVersionAndBuild() {
        #expect(MenuModel.version("0.1.0", build: "7") == "Version 0.1.0 (7)")
    }

    @Test func nothingIsRemovedWhileQuitting() async throws {
        let model = try await uploading()
        let quitting = try await waiting { await model.quit() }

        #expect(!model.canRemoveThisMac)
        client.letUnmountingAllFinish()
        await quitting.value
        await model.removeThisMac()

        #expect(!client.calls.contains("removeDevice"))
    }
}
