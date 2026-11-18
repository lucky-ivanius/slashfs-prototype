extension AppModel {
    /// The name onboarding suggests for the first Drive: the one `slashfs init` gives a Drive
    /// when it is named none.
    public static let defaultDriveName = "Drive"

    /// Makes a Drive called `name` with `slashfs init`. On a Mac without the Master Key, for
    /// an account with no Drives yet, this sets slashfs up: the CLI makes the Master Key and
    /// sends its Recovery Phrase, which ``recoveryPhrase`` then holds for its sheet.
    ///
    /// - Returns: How it went, or `nil` if the calling task was cancelled first.
    public func makeDrive(named name: String) async -> MakeDriveOutcome? {
        do {
            // `--` keeps a name that starts with `-` from being read as an option.
            let result = try await cli.result(of: ["init", "--", name], as: InitResult.self) {
                event in
                guard case .recoveryPhrase(let words) = event else { return }
                await self.recoveryPhraseSent(words)
            }
            return .made(name: result.name)
        } catch let error as CLIError {
            return .failed(MakeDriveFailure(error, name: name))
        } catch {
            // Cancelled. A phrase already sent stays: its Master Key is in the Keychain.
            return nil
        }
    }

    /// Drops the Recovery Phrase, once its sheet closes.
    public func forgetRecoveryPhrase() {
        recoveryPhrase = nil
    }

    private func recoveryPhraseSent(_ words: [String]) {
        recoveryPhrase = RecoveryPhrase(words: words)
    }
}
