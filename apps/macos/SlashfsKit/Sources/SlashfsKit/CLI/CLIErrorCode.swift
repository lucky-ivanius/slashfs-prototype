/// The code of an `error` event: why a command failed, as the CLI tells failures apart.
///
/// The CLI lists every code in one place (`crates/cli/src/json.rs`). A code this App does
/// not know yet still decodes, so a newer CLI's failure shows its message.
public struct CLIErrorCode: RawRepresentable, Hashable, Sendable, Decodable {
    public let rawValue: String

    public init(rawValue: String) {
        self.rawValue = rawValue
    }

    /// The command has no `--json` output yet.
    public static let jsonUnsupported = Self(rawValue: "json_unsupported")
    /// `login` gave up: nobody finished signing in in the browser within 5 minutes.
    public static let signInTimedOut = Self(rawValue: "sign_in_timed_out")
    /// This Mac has no sign-in session for the network, or it expired or was refused.
    public static let notSignedIn = Self(rawValue: "not_signed_in")
    /// The account has Drives, but this Mac has no Master Key that opens them.
    public static let noMasterKey = Self(rawValue: "no_master_key")
}
