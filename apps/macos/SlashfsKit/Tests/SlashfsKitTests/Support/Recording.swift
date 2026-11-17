import Foundation

/// A recorded event stream in `fixtures/cli-json/` at the repo root. The CLI's Rust tests
/// compare its output with the same files.
enum Recording: String {
    case statusDrives = "status-drives"
    case statusEmpty = "status-empty"
    case errorJSONUnsupported = "error-json-unsupported"
    case unknownVersion = "unknown-version"
    case sessionSignedIn = "session-signed-in"
    case sessionSignedOut = "session-signed-out"
    case loginSignedIn = "login-signed-in"
    case loginTimedOut = "login-timed-out"
    case loginCancelled = "login-cancelled"
    case driveList = "drive-list"
    case driveListEmpty = "drive-list-empty"
    case driveListNotSignedIn = "drive-list-not-signed-in"
    case driveListNoMasterKey = "drive-list-no-master-key"
    case statusWatchCommit = "status-watch-commit"
    case statusWatchBlocked = "status-watch-blocked"

    /// `fixtures/cli-json/`, found from this file's place in the repo:
    /// `apps/macos/SlashfsKit/Tests/SlashfsKitTests/Support/Recording.swift`.
    private static let folder = (0..<7)
        .reduce(URL(filePath: #filePath)) { url, _ in url.deletingLastPathComponent() }
        .appending(path: "fixtures/cli-json")

    var url: URL {
        Self.folder.appending(path: "\(rawValue).jsonl")
    }
}
