extension AppModel {
    /// Puts the Master Key back on this Mac from the phrase in ``recoveryEntry``, with
    /// `slashfs recover`. The phrase goes to the CLI on stdin, never in its arguments.
    ///
    /// Once the Master Key is back, ``recoveryEntry`` is emptied. If the phrase is refused,
    /// its words are kept, with the refused one marked, so the user can fix it. Does nothing
    /// until every field has a word, or while a recovery is running.
    public func recover() async {
        guard recoveryEntry.isComplete, recovery != .recovering else { return }
        recovery = .recovering
        do {
            _ = try await cli.result(
                of: ["recover"], as: UnreadResult.self, input: recoveryEntry.input)
            recoveryEntry = RecoveryPhraseEntry()
            recovery = .recovered
        } catch let error as CLIError {
            let failure = RecoveryFailure(error)
            if case .unknownWord(let place) = failure {
                recoveryEntry.refuseWord(at: place - 1)
            }
            recovery = .failed(failure)
        } catch {
            // Cancelled: the CLI has stopped, and nothing was tried.
            recovery = .notStarted
        }
    }

    /// Drops whatever was typed into recovery, as when its window closes.
    public func forgetRecoveryEntry() {
        recoveryEntry = RecoveryPhraseEntry()
        if recovery != .recovering {
            recovery = .notStarted
        }
    }
}
