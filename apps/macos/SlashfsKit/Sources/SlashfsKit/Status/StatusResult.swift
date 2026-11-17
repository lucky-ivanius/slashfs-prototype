/// The `result` event of `slashfs status`.
struct StatusResult: Sendable, Decodable {
    /// Every Drive mounted on this Mac, on any network.
    let drives: [MountedDrive]
}
