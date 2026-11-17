/// The `result` event of `slashfs drives`.
struct DrivesResult: Sendable, Decodable {
    /// Every Drive the user owns on the network, by name.
    let drives: [Drive]
}
