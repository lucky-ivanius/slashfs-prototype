import Foundation

/// The latest Commit that landed on a mounted Drive.
public struct LastCommit: Sendable, Equatable, Decodable {
    /// When the Drive's Head moved to it.
    public let date: Date
    /// How long it took.
    public let duration: Duration
    /// How many Packs it uploaded.
    public let packs: Int
    /// The size of those Packs.
    public let packBytes: UInt64

    public init(date: Date, duration: Duration, packs: Int, packBytes: UInt64) {
        self.date = date
        self.duration = duration
        self.packs = packs
        self.packBytes = packBytes
    }

    private enum CodingKeys: String, CodingKey {
        case atUnixSecs = "at_unix_secs"
        case tookMilliseconds = "took_ms"
        case packs
        case packBytes = "pack_bytes"
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        let seconds = try container.decode(UInt64.self, forKey: .atUnixSecs)
        date = Date(timeIntervalSince1970: TimeInterval(seconds))
        let milliseconds = try container.decode(Int64.self, forKey: .tookMilliseconds)
        duration = .milliseconds(milliseconds)
        packs = try container.decode(Int.self, forKey: .packs)
        packBytes = try container.decode(UInt64.self, forKey: .packBytes)
    }
}
