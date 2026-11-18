import Foundation
import Testing

@testable import SlashfsKit

/// Recovery's 24 numbered fields.
struct RecoveryPhraseEntryTests {
    @Test func pastingAWholePhraseIntoTheFirstFieldSpreadsItOverAllOfThem() {
        var entry = RecoveryPhraseEntry()

        entry[0] = Recording.recordedPhrase.joined(separator: " ")

        #expect(entry.words == Recording.recordedPhrase)
        #expect(entry.isComplete)
    }

    @Test func aPhrasePastedLowerDownFillsOnlyTheFieldsFromThereOn() {
        var entry = RecoveryPhraseEntry()

        entry[20] = Recording.recordedPhrase.joined(separator: "\n")

        #expect(entry.words.prefix(20) == ArraySlice(repeating: "", count: 20))
        #expect(entry.words.suffix(4) == Recording.recordedPhrase.prefix(4))
    }

    @Test func fieldNumbersInAPastedListAreLeftOut() {
        var entry = RecoveryPhraseEntry()

        entry[0] = "1. foam  2. ketchup\n3) cattle 4 exist"

        #expect(entry.words.prefix(5) == ["foam", "ketchup", "cattle", "exist", ""])
    }

    @Test func spacesAroundOneTypedWordAreDropped() {
        var entry = RecoveryPhraseEntry()

        entry[5] = " ugly "

        #expect(entry[5] == "ugly")
    }

    @Test func clearingAFieldLeavesTheEntryIncomplete() {
        var entry = RecoveryPhraseEntry()
        entry[0] = Recording.recordedPhrase.joined(separator: " ")

        entry[7] = ""

        #expect(entry.isComplete == false)
        #expect(entry.isEmpty == false)
    }

    @Test func theCLIReadsTheWordsOnOneLine() {
        var entry = RecoveryPhraseEntry()
        entry[0] = Recording.recordedPhrase.joined(separator: "  ")

        let line = String(decoding: entry.input, as: UTF8.self)

        #expect(line == Recording.recordedPhrase.joined(separator: " ") + "\n")
    }

    @Test func theEntryNeverDescribesItsWords() {
        var entry = RecoveryPhraseEntry()
        entry[0] = Recording.recordedPhrase.joined(separator: " ")
        var dumped = ""
        dump(entry, to: &dumped)

        for shown in [String(describing: entry), String(reflecting: entry), dumped] {
            for word in Recording.recordedPhrase {
                #expect(shown.contains(word) == false, "\(word) is in \(shown)")
            }
        }
    }
}
