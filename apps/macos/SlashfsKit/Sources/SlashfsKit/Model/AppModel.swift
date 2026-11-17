import Observation

/// The App's state, which its views render. It learns everything through ``CLI``.
@MainActor
@Observable
public final class AppModel {
    /// The Drives mounted on this Mac, as last read.
    public private(set) var status: StatusState = .notRead

    @ObservationIgnored private let cli: CLI

    public init(cli: CLI) {
        self.cli = cli
    }

    /// Reads which Drives are mounted, with `slashfs status`. If the read is cancelled, the
    /// status stays as it was.
    public func readStatus() async {
        do {
            let result = try await cli.result(of: ["status"], as: StatusResult.self)
            status = .read(result.drives)
        } catch let error as CLIError {
            status = .failed(error)
        } catch {
            // Cancelled: nothing new is known.
        }
    }
}
