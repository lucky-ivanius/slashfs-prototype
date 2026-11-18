import Foundation
import Testing

@testable import SlashfsKit

/// The check that the user wrote the Recovery Phrase down: 3 of its words, chosen at random,
/// typed back.
struct RecoveryPhraseTests {
    let phrase = RecoveryPhrase(words: Recording.recordedPhrase)

    /// The right answers for `phrase`'s checked words.
    var rightAnswers: [String] {
        phrase.checkedWords.map { phrase.words[$0] }
    }

    @Test func threeDifferentWordsOfThePhraseAreAskedForInOrder() {
        #expect(phrase.checkedWords.count == 3)
        #expect(Set(phrase.checkedWords).count == 3)
        #expect(phrase.checkedWords.filter { phrase.words.indices.contains($0) == false } == [])
        #expect(phrase.checkedWords == phrase.checkedWords.sorted())
    }

    @Test func theWordsAskedForAreChosenAtRandom() {
        let asked = Set((0..<50).map { _ in RecoveryPhrase(words: Recording.recordedPhrase).checkedWords })

        // 50 picks of 3 places out of 24 coming out all the same is a 1 in 2024^49 chance.
        #expect(asked.count > 1)
    }

    @Test func theRightWordsPassWhateverTheirCaseAndSpacing() {
        let typed = rightAnswers.map { "  \($0.uppercased())\n" }

        #expect(phrase.isWrittenDown(answers: rightAnswers))
        #expect(phrase.isWrittenDown(answers: typed))
    }

    @Test(arguments: 0..<3)
    func oneWrongWordFails(wrong: Int) {
        var answers = rightAnswers
        answers[wrong] = "abandon"

        #expect(phrase.isWrittenDown(answers: answers) == false)
    }

    @Test func missingAnswersFail() {
        #expect(phrase.isWrittenDown(answers: []) == false)
        #expect(phrase.isWrittenDown(answers: ["", "", ""]) == false)
        #expect(phrase.isWrittenDown(answers: Array(rightAnswers.prefix(2))) == false)
    }

    @Test func thePhraseNeverDescribesItsWords() {
        var dumped = ""
        dump(phrase, to: &dumped)

        for shown in [String(describing: phrase), String(reflecting: phrase), dumped] {
            for word in Recording.recordedPhrase {
                #expect(shown.contains(word) == false, "\(word) is in \(shown)")
            }
        }
    }
}
