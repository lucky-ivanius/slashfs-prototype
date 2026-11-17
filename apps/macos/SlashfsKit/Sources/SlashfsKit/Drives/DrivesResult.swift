/// The `result` event of `slashfs drive list`.
struct DrivesResult: Sendable, Decodable {
    /// Every Drive the user owns on the network, by name.
    let drives: [Drive]
}
