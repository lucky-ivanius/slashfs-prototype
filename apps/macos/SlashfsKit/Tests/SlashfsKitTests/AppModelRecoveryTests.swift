import Foundation
import Testing

@testable import SlashfsKit

/// Putting the Master Key back on a new Mac, as the state model runs `slashfs recover` with
/// the phrase typed into recovery.
@MainActor
struct AppModelRecoveryTests {
    let fake: FakeCLI
    let model: AppModel

    init() throws {
        fake = try FakeCLI()
        model = AppModel(
            cli: CLI(executable: fake.executable, network: .galileo),
            desktop: FakeDesktop().desktop)
    }

    /// Types `words` into recovery's fields, one each.
    func type(_ words: [String]) {
        for (place, word) in words.enumerated() {
            model.recoveryEntry[place] = word
        }
    }

    @Test func thePhraseGoesToStdinAndNowhereInTheArguments() async throws {
        try fake.replay(.recoverRecovered)
        type(Recording.recordedPhrase)

        await model.recover()

        let arguments = try fake.arguments()
        #expect(arguments == ["--json", "--network", "galileo", "recover"])
        #expect(try fake.input() == Recording.recordedPhrase.joined(separator: " ") + "\n")
        for word in Recording.recordedPhrase {
            #expect(arguments.contains { $0.contains(word) } == false)
        }
    }

    @Test func onceRecoveredTheStateModelHoldsNoCopyOfThePhrase() async throws {
        try fake.replay(.recoverRecovered)
        type(Recording.recordedPhrase)

        await model.recover()

        #expect(model.recovery == .recovered)
        #expect(model.recoveryEntry.isEmpty)
        #expect(model.recoveryEntry == RecoveryPhraseEntry())
    }

    @Test func aWordThatIsNotARecoveryPhraseWordIsMarkedAndTheRestAreKept() async throws {
        try fake.replay(.recoverInvalidWord, then: .exit(1))
        var mistyped = Recording.recordedPhrase
        mistyped[2] = "zzmistyped"
        type(mistyped)

        await model.recover()

        #expect(model.recovery == .failed(.unknownWord(place: 3)))
        #expect(model.recoveryEntry.refusedWord == 2)
        #expect(model.recoveryEntry.words == mistyped)
    }

    @Test func fixingTheRefusedWordClearsItsMarkAndLeavesTheOthers() async throws {
        try fake.replay(.recoverInvalidWord, then: .exit(1))
        var mistyped = Recording.recordedPhrase
        mistyped[2] = "zzmistyped"
        type(mistyped)
        await model.recover()

        model.recoveryEntry[2] = "cattle"

        #expect(model.recoveryEntry.refusedWord == nil)
        #expect(model.recoveryEntry.words == Recording.recordedPhrase)
    }

    @Test(arguments: [
        (Recording.recoverWrongPhrase, RecoveryFailure.wrongPhrase),
        (.recoverNothingToRecover, .nothingToRecover),
        (.recoverNotSignedIn, .notSignedIn),
    ])
    func eachWayOfFailingIsToldApartAndKeepsTheWords(
        recording: Recording, failure: RecoveryFailure
    ) async throws {
        try fake.replay(recording, then: .exit(1))
        type(Recording.recordedPhrase)

        await model.recover()

        #expect(model.recovery == .failed(failure))
        #expect(model.recoveryEntry.words == Recording.recordedPhrase)
        #expect(model.recoveryEntry.refusedWord == nil)
    }

    @Test func nothingRunsUntilEveryFieldHasAWord() async throws {
        type(Array(Recording.recordedPhrase.dropLast()))

        await model.recover()

        #expect(fake.hasRun == false)
        #expect(model.recovery == .notStarted)
    }

    @Test func closingRecoveryDropsTheWordsTyped() async throws {
        try fake.replay(.recoverWrongPhrase, then: .exit(1))
        type(Recording.recordedPhrase)
        await model.recover()

        model.forgetRecoveryEntry()

        #expect(model.recoveryEntry.isEmpty)
        #expect(model.recovery == .notStarted)
    }
}
