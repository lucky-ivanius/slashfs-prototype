import Foundation

/// One event the CLI wrote under `--json`, as far as this App reads it.
enum Event: Sendable {
    /// The command succeeded. Holds the whole line, for the command's own fields.
    case result(Data)
    /// The command failed.
    case error(code: CLIErrorCode, message: String)
    /// The command asks for this web page to be opened in the user's browser, as `login`
    /// does with its sign-in page.
    case openURL(URL)
    /// One report of `status --watch`: every Drive mounted on this Mac, as `status` lists
    /// them.
    case status([MountedDrive])
    /// Another event before the final one, such as `progress`. Nothing reads these yet.
    case other

    /// The contract's major versions this App reads.
    static let supportedVersions: Set<Int> = [1]

    /// The event on `line`.
    ///
    /// - Throws: ``CLIError/unsupportedVersion(_:)`` for an event of a major version this
    ///   App doesn't know, and ``CLIError/unreadableOutput`` for a line that is not an event.
    init(line: String) throws(CLIError) {
        let data = Data(line.utf8)
        let decoder = JSONDecoder()
        guard let envelope = try? decoder.decode(Envelope.self, from: data) else {
            throw .unreadableOutput
        }
        guard Self.supportedVersions.contains(envelope.v) else {
            throw .unsupportedVersion(envelope.v)
        }
        switch envelope.event {
        case "result":
            self = .result(data)
        case "error":
            guard let error = try? decoder.decode(ErrorBody.self, from: data) else {
                throw .unreadableOutput
            }
            self = .error(code: error.code, message: error.message)
        case "open_url":
            // Only a web page: the App opens it with NSWorkspace, which would also launch
            // an app for a `file:` URL or another scheme.
            guard let body = try? decoder.decode(OpenURLBody.self, from: data),
                let url = URL(string: body.url),
                let scheme = url.scheme?.lowercased(), ["https", "http"].contains(scheme),
                url.host() != nil
            else {
                throw .unreadableOutput
            }
            self = .openURL(url)
        case "status":
            guard let body = try? decoder.decode(StatusResult.self, from: data) else {
                throw .unreadableOutput
            }
            self = .status(body.drives)
        default:
            self = .other
        }
    }

    /// Whether this event ends a command.
    var isFinal: Bool {
        switch self {
        case .result, .error: true
        case .openURL, .status, .other: false
        }
    }

    /// The fields every event has.
    private struct Envelope: Decodable {
        let v: Int
        let event: String
    }

    /// An `error` event's own fields.
    private struct ErrorBody: Decodable {
        let code: CLIErrorCode
        let message: String
    }

    /// An `open_url` event's own fields.
    private struct OpenURLBody: Decodable {
        let url: String
    }
}
