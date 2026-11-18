import Foundation

/// Why running the CLI failed.
public enum CLIError: Error, Equatable, Sendable {
    /// The CLI could not be started.
    case couldNotStart(String)
    /// The CLI's output is a major version of the contract this App doesn't know, so the App
    /// reads none of it.
    case unsupportedVersion(Int)
    /// A line of the CLI's output is not an event this App can read. The line itself is not
    /// kept: an event may carry a secret.
    case unreadableOutput
    /// The command ended with an `error` event. `word` is the place, counting from 1, of
    /// the Recovery Phrase word `recover` refused, if it refused one.
    case command(code: CLIErrorCode, message: String, word: Int?)
    /// The CLI exited without a `result` or `error` event.
    case noFinalEvent(exitStatus: Int32)
}

extension CLIError: LocalizedError {
    public var errorDescription: String? {
        switch self {
        case .couldNotStart(let reason):
            "slashfs could not be started: \(reason)"
        case .unsupportedVersion(let version):
            "The slashfs inside this App writes version \(version) of its output, which this App "
                + "can't read. Reinstall slashfs."
        case .unreadableOutput:
            "slashfs wrote output this App can't read. Reinstall slashfs."
        case .command(_, let message, _):
            message
        case .noFinalEvent(let exitStatus):
            "slashfs stopped without saying how the command went (exit status \(exitStatus))."
        }
    }
}
