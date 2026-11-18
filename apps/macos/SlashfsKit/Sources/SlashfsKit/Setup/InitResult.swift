/// The `result` event of `slashfs init`, once the Drive is made.
struct InitResult: Sendable, Decodable {
    /// The new Drive's name.
    let name: String
}
