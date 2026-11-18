import Foundation

/// The Recovery Phrase of the Master Key `slashfs init` has just made, shown once so the
/// user can write it down, and the 3 words they type back to show they did.
///
/// It is the Master Key in words, so it never describes, prints or mirrors its words: a log
/// line, a debugger's summary or `dump` shows only how many there are.
public struct RecoveryPhrase: Sendable, Equatable {
    /// How many words a Recovery Phrase has.
    public static let wordCount = 24
    /// How many of its words the user types back before going on.
    public static let checkedWordCount = 3

    /// The words, in order.
    public let words: [String]
    /// The places of the words the user types back, counting from 0, in order. They are
    /// chosen at random, and differ from each other.
    public let checkedWords: [Int]

    /// The phrase of `words`, with 3 of its words chosen at random to check.
    init(words: [String]) {
        self.words = words
        checkedWords = Array(words.indices.shuffled().prefix(Self.checkedWordCount)).sorted()
    }

    /// Whether `answers`, typed for ``checkedWords`` in their order, are those words. Case
    /// and spaces around a word don't matter.
    public func isWrittenDown(answers: [String]) -> Bool {
        guard answers.count == checkedWords.count else { return false }
        return zip(checkedWords, answers).allSatisfy { place, answer in
            answer.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() == words[place]
        }
    }
}

extension RecoveryPhrase: CustomStringConvertible, CustomDebugStringConvertible,
    CustomReflectable
{
    public var description: String { "RecoveryPhrase(\(words.count) words, not shown)" }
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: [:]) }
}
