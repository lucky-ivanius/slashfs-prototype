/// The `result` event of `slashfs session`.
struct SessionResult: Sendable, Decodable {
    /// Whether this Mac has a session for the network that is fresh or can be refreshed.
    let isSignedIn: Bool

    private enum CodingKeys: String, CodingKey {
        case isSignedIn = "signed_in"
    }
}
