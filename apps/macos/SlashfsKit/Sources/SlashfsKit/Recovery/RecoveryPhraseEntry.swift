import Foundation

/// The 24 words of a Recovery Phrase as the user types them into recovery's numbered fields.
///
/// Like ``RecoveryPhrase``, it never describes, prints or mirrors its words.
public struct RecoveryPhraseEntry: Sendable, Equatable {
    /// The words typed so far, one per field, in order. A field not filled in yet is empty.
    public private(set) var words = Array(repeating: "", count: RecoveryPhrase.wordCount)
    /// The place, counting from 0, of the word the CLI last refused as not a Recovery Phrase
    /// word, until that word is changed.
    public private(set) var refusedWord: Int?

    /// An entry with every field empty.
    public init() {}

    /// The word in field `place`, counting from 0. Setting it to text with several words,
    /// as pasting a whole phrase does, spreads them over this field and the ones after it.
    public subscript(place: Int) -> String {
        get { words[place] }
        set { enter(newValue, at: place) }
    }

    /// Whether every field has a word.
    public var isComplete: Bool {
        words.allSatisfy { $0.isEmpty == false }
    }

    /// Whether no field has a word.
    public var isEmpty: Bool {
        words.allSatisfy(\.isEmpty)
    }

    /// The phrase as `slashfs recover` reads it from stdin: the words, separated by spaces,
    /// on one line.
    var input: Data {
        Data((words.joined(separator: " ") + "\n").utf8)
    }

    /// Marks the word at `place`, counting from 0, as one the CLI refused.
    mutating func refuseWord(at place: Int) {
        guard words.indices.contains(place) else { return }
        refusedWord = place
    }

    /// Puts the words of `text` in field `place` and the fields after it, one each, leaving
    /// out any that don't fit. A field number on its own, such as `3.` in a numbered list
    /// pasted from a note, isn't a word, so it is left out too.
    private mutating func enter(_ text: String, at place: Int) {
        guard words.indices.contains(place) else { return }
        let typed = text.split(whereSeparator: \.isWhitespace).filter { Self.isFieldNumber($0) == false }
        guard typed.count > 1 else {
            set(typed.first.map(String.init) ?? "", at: place)
            return
        }
        for (offset, word) in typed.prefix(words.count - place).enumerated() {
            set(String(word), at: place + offset)
        }
    }

    private mutating func set(_ word: String, at place: Int) {
        words[place] = word
        if refusedWord == place {
            refusedWord = nil
        }
    }

    /// Whether `token` is a field number, such as `3`, `3.` or `3)`, rather than a word.
    private static func isFieldNumber(_ token: Substring) -> Bool {
        let number = token.trimmingCharacters(in: CharacterSet(charactersIn: ".)"))
        return number.isEmpty == false && number.allSatisfy(\.isNumber)
    }
}

extension RecoveryPhraseEntry: CustomStringConvertible, CustomDebugStringConvertible,
    CustomReflectable
{
    public var description: String {
        let typed = words.count { $0.isEmpty == false }
        return "RecoveryPhraseEntry(\(typed) of \(words.count) words, not shown)"
    }
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: [:]) }
}
