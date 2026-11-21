/// A warning before something that can't be undone: its title, what it costs, and the
/// buttons that go on and that don't. The app shows it as an alert.
public struct Warning: Equatable, Sendable {
    /// What the user is about to do, as a question.
    public let title: String
    /// What it costs.
    public let message: String
    /// The button that goes on, shown as destructive.
    public let confirm: String
    /// The button that doesn't.
    public let cancel: String

    /// A warning titled `title`.
    public init(title: String, message: String, confirm: String, cancel: String) {
        self.title = title
        self.message = message
        self.confirm = confirm
        self.cancel = cancel
    }
}
