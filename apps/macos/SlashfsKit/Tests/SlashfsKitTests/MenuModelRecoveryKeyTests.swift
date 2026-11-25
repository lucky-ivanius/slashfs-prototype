import Foundation
import SlashfsKit
import Testing

/// "Show Recovery Key" in Settings and the reminder to copy it (SPEC §5.8, ADR-0019).
@MainActor
struct MenuModelRecoveryKeyTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let ownerCheck = FakeOwnerCheck()
    let pasteboard = FakePasteboard()

    static let work = DriveInfo(id: "work", name: "Work")

    init() {
        client.have([Self.work])
    }

    func started(ownerCheck: FakeOwnerCheck? = nil) async -> MenuModel {
        let pasteboard = pasteboard
        let model = MenuModel(
            client: client, toggles: MemoryToggles(["work"]), progress: MemoryOnboarding(),
            ownerCheck: ownerCheck ?? self.ownerCheck, copy: { pasteboard.copy($0) },
            openURL: { _ in })
        await model.start()
        return model
    }

    // MARK: The Recovery Key screen

    @Test func itShowsTheWordsAndTheCodeOnceTheOwnerConfirms() async {
        let model = await started()
        #expect(model.canShowRecoveryKey)

        await model.showRecoveryKey()

        #expect(ownerCheck.reasons == ["show your Recovery Key"])
        #expect(model.recoveryKey == FakeClient.key)
        #expect(model.recoveryKeyWindowRequests == 1)
    }

    @Test func cancellingTheOwnerCheckShowsNothingAndReadsNoKey() async {
        ownerCheck.answer = .success(false)
        let model = await started()

        await model.showRecoveryKey()

        #expect(model.recoveryKey == nil)
        #expect(model.recoveryKeyWindowRequests == 0)
        #expect(client.keyReads == 0)
        #expect(model.problem == nil)
    }

    @Test func aMacThatCantCheckItsOwnerShowsNothingAndSaysWhy() async {
        ownerCheck.answer = .failure(.Failed(detail: "this Mac has no password set"))
        let model = await started()

        await model.showRecoveryKey()

        #expect(model.recoveryKey == nil)
        #expect(client.keyReads == 0)
        #expect(
            model.recoveryKeyProblemLines == [
                "Couldn't show your Recovery Key", "this Mac has no password set",
            ])
    }

    @Test func withNoOwnerCheckTheKeyNeverShows() async {
        let model = MenuModel(
            client: client, toggles: MemoryToggles(["work"]), progress: MemoryOnboarding(),
            openURL: { _ in })
        await model.start()

        await model.showRecoveryKey()

        #expect(model.recoveryKey == nil)
        #expect(client.keyReads == 0)
    }

    @Test func aMacThatLostTheMasterKeySaysSo() async {
        let model = await started()
        client.loseTheMasterKey()

        await model.showRecoveryKey()

        #expect(model.recoveryKey == nil)
        #expect(model.problem == .recoveryKeyNotOnThisMac)
    }

    @Test func eachCopyButtonCopiesItsOwnFormOfTheKey() async {
        let model = await started()
        await model.showRecoveryKey()

        await model.copyRecoveryKey(.words)
        #expect(model.copiedRecoveryKey == .words)
        await model.copyRecoveryKey(.code)

        #expect(
            pasteboard.copied == [
                FakeClient.key.words.joined(separator: " "), FakeClient.key.code,
            ])
        #expect(model.copiedRecoveryKey == .code)
        #expect(client.copiedCalls == 2)
    }

    @Test func closingTheWindowForgetsTheKey() async {
        let model = await started()
        await model.showRecoveryKey()
        await model.copyRecoveryKey(.code)

        model.hideRecoveryKey()

        #expect(model.recoveryKey == nil)
        #expect(model.copiedRecoveryKey == nil)
        await model.copyRecoveryKey(.words)
        #expect(pasteboard.copied == [FakeClient.key.code])
    }

    @Test func theKeyDoesntShowDuringSetupOrSignedOut() async {
        client.accountHas([Self.work])
        let settingUp = await started()
        #expect(settingUp.onboarding == .enterRecoveryKey)
        #expect(!settingUp.canShowRecoveryKey)
        await settingUp.showRecoveryKey()
        #expect(ownerCheck.reasons.isEmpty)

        let signedOut = FakeClient()
        let model = MenuModel(
            client: signedOut, toggles: MemoryToggles(), progress: MemoryOnboarding(),
            ownerCheck: ownerCheck, openURL: { _ in })
        await model.start()
        #expect(!model.canShowRecoveryKey)
    }

    @Test func signingOutForgetsTheKeyThatShows() async {
        let model = await started()
        await model.showRecoveryKey()

        await model.signOut()

        #expect(model.recoveryKey == nil)
    }

    // MARK: The reminder

    @Test func withOnlyOneMacTheMenuRemindsTheUserToCopyTheirKey() async {
        client.reminds(true)

        let model = await started()

        #expect(model.remindsOfRecoveryKey)
        #expect(model.menu.contains(.button("Copy Your Recovery Key…", .showRecoveryKey)))
        #expect(model.recoveryKeyDetail == "Not copied yet. Keep a copy in case you lose this Mac.")
    }

    @Test func theReminderStopsOnceTheUserCopiesTheKey() async {
        client.reminds(true)
        let model = await started()
        await model.showRecoveryKey()

        await model.copyRecoveryKey(.code)

        #expect(!model.remindsOfRecoveryKey)
        #expect(!model.menu.contains(.button("Copy Your Recovery Key…", .showRecoveryKey)))
        let relaunched = await started()
        #expect(!relaunched.remindsOfRecoveryKey)
    }

    @Test func theReminderStopsOnceASecondMacHasOpenedADrive() async {
        client.reminds(true)
        let model = await started()
        #expect(model.remindsOfRecoveryKey)

        // Another Mac mounts a Drive; this Mac hears it the next time it lists the Drives.
        client.reminds(false)
        let relaunched = await started()

        #expect(!relaunched.remindsOfRecoveryKey)
        #expect(!relaunched.menu.contains(.button("Copy Your Recovery Key…", .showRecoveryKey)))
    }

    @Test func theReminderIsAskedAgainOnceThisMacsFirstMountRecordsItsDevice() async throws {
        client.reminds(true)
        let model = await started()
        #expect(model.remindsOfRecoveryKey)

        // This Mac is the account's second: its mount records its device ID.
        client.reminds(false)
        client.report("work", .mounted)

        try await waitUntil { !model.remindsOfRecoveryKey }
    }

    @Test func openingSettingsAsksAboutTheReminderAgain() async {
        client.reminds(true)
        let model = await started()

        client.reminds(false)
        await model.refreshRecoveryKeyReminder()

        #expect(!model.remindsOfRecoveryKey)
    }

    @Test func noReminderShowsWhileSettingUp() async {
        client.accountHas([Self.work])
        client.reminds(true)

        let model = await started()

        #expect(model.onboarding == .enterRecoveryKey)
        #expect(!model.menu.contains(.button("Copy Your Recovery Key…", .showRecoveryKey)))
    }

    @Test func aReminderTheClientCantCheckStaysOff() async {
        client.failRemindingOfTheRecoveryKey(with: .Failed(detail: "offline"))

        let model = await started()

        #expect(!model.remindsOfRecoveryKey)
        #expect(model.problem == nil)
    }
}
