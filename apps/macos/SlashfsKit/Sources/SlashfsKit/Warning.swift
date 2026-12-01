public struct Warning: Equatable, Sendable {
    public let title: String
    public let message: String
    public let confirm: String
    public let cancel: String

    public init(title: String, message: String, confirm: String, cancel: String) {
        self.title = title
        self.message = message
        self.confirm = confirm
        self.cancel = cancel
    }
}
