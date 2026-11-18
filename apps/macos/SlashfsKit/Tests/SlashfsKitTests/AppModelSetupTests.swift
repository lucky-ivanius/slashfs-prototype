import Foundation
import Testing

@testable import SlashfsKit

/// Setting slashfs up and making Drives, as the state model runs `slashfs init`.
@MainActor
struct AppModelSetupTests {
    let fake: FakeCLI
    let model: AppModel

    init() throws {
        fake = try FakeCLI()
        model = AppModel(
            cli: CLI(executable: fake.executable, network: .galileo),
            desktop: FakeDesktop().desktop)
    }

    @Test func theFirstDriveMakesTheMasterKeyAndHoldsItsRecoveryPhraseForTheSheet() async throws {
        try fake.replay(.initFirstDrive)

        let outcome = await model.makeDrive(named: "Drive")

        #expect(try fake.arguments() == ["--json", "--network", "galileo", "init", "--", "Drive"])
        #expect(outcome == .made(name: "Drive"))
        let phrase = try #require(model.recoveryPhrase)
        #expect(phrase.words == Recording.recordedPhrase)
    }

    @Test func onboardingSuggestsTheNameTheCLIGivesADriveNamedNone() async throws {
        // The CLI's test of init-first-drive.jsonl makes the Drive with its default name.
        try fake.replay(.initFirstDrive)

        let outcome = await model.makeDrive(named: AppModel.defaultDriveName)

        #expect(outcome == .made(name: AppModel.defaultDriveName))
    }

    @Test func aLaterDriveOnASetUpMacShowsNoPhrase() async throws {
        try fake.replay(.initAnotherDrive)

        let outcome = await model.makeDrive(named: "Photos")

        #expect(outcome == .made(name: "Photos"))
        #expect(model.recoveryPhrase == nil)
    }

    @Test func aNameStartingWithADashIsPassedAsTheNameNotAnOption() async throws {
        try fake.replay(.initAnotherDrive)

        _ = await model.makeDrive(named: "--help")

        #expect(try fake.arguments().suffix(2) == ["--", "--help"])
    }

    @Test(arguments: [
        (
            Recording.initInvalidName, "Photos/2026",
            MakeDriveFailure.invalidName(
                reason: #""Photos/2026" can't be a Drive name: it has a `/` in it"#)
        ),
        (.initNameTaken, "Photos", .nameTaken(name: "Photos")),
        (.initNotSignedIn, "Photos", .notSignedIn),
        (.initNoMasterKey, "Photos", .noMasterKey),
    ])
    func eachWayOfFailingIsToldApart(
        recording: Recording, name: String, failure: MakeDriveFailure
    ) async throws {
        try fake.replay(recording, then: .exit(1))

        let outcome = await model.makeDrive(named: name)

        #expect(outcome == .failed(failure))
        #expect(model.recoveryPhrase == nil)
    }

    @Test func theStateModelHoldsNoPhraseOnceTheSheetCloses() async throws {
        try fake.replay(.initFirstDrive)
        _ = await model.makeDrive(named: "Drive")
        let phrase = try #require(model.recoveryPhrase)
        let answers = phrase.checkedWords.map { phrase.words[$0] }
        try #require(phrase.isWrittenDown(answers: answers))

        model.forgetRecoveryPhrase()

        #expect(model.recoveryPhrase == nil)
    }
}
