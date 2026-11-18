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
    case initFirstDrive = "init-first-drive"
    case initAnotherDrive = "init-another-drive"
    case initInvalidName = "init-invalid-name"
    case initNameTaken = "init-name-taken"
    case initNotSignedIn = "init-not-signed-in"
    case initNoMasterKey = "init-no-master-key"
    case recoverRecovered = "recover-recovered"
    case recoverInvalidWord = "recover-invalid-word"
    case recoverWrongPhrase = "recover-wrong-phrase"
    case recoverNothingToRecover = "recover-nothing-to-recover"
    case recoverNotSignedIn = "recover-not-signed-in"

    /// The Recovery Phrase in `init-first-drive.jsonl`. `recover-recovered.jsonl` and
    /// `recover-invalid-word.jsonl` record `recover` given this phrase, the latter with its
    /// third word mistyped.
    static let recordedPhrase = [
        "foam", "ketchup", "cattle", "exist", "effort", "ugly", "excess", "truth", "actual",
        "slow", "midnight", "notice", "achieve", "survey", "castle", "fault", "all", "stock",
        "steak", "fit", "trigger", "arm", "repair", "bracket",
    ]

    /// `fixtures/cli-json/`, found from this file's place in the repo:
    /// `apps/macos/SlashfsKit/Tests/SlashfsKitTests/Support/Recording.swift`.
    private static let folder = (0..<7)
        .reduce(URL(filePath: #filePath)) { url, _ in url.deletingLastPathComponent() }
        .appending(path: "fixtures/cli-json")

    var url: URL {
        Self.folder.appending(path: "\(rawValue).jsonl")
    }
}
