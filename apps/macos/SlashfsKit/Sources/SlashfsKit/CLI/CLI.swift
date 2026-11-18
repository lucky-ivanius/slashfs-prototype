import Foundation
import os

/// Runs the `slashfs` CLI and reads its `--json` output. This is the only place in the App
/// that starts a process (ADR-0013).
///
/// Every command runs as `slashfs --json --network <network> <arguments>`. The CLI writes
/// one JSON event per line on stdout, ending with one `result` or `error` event. Its stderr
/// is left to the App's own.
public struct CLI: Sendable {
    /// The `slashfs` binary to run.
    public let executable: URL
    /// The network every command works on.
    public let network: Network

    public init(executable: URL, network: Network) {
        self.executable = executable
        self.network = network
    }

    /// Runs the command `arguments`, waits for it to exit, and returns its `result` event,
    /// decoded as `Value`.
    ///
    /// `input`, if there is any, is written to the command's stdin, which is then closed.
    /// This is how a secret, such as the Recovery Phrase, reaches the CLI: never in its
    /// arguments, which every process on this Mac can read. Without `input`, stdin is empty.
    ///
    /// `onEvent` is handed each event before the final one, such as `open_url`, as it
    /// arrives. The next line isn't read until it returns.
    ///
    /// Cancelling the calling task kills the CLI's process, waits for it to exit, and then
    /// throws `CancellationError`.
    ///
    /// - Throws: A ``CLIError`` if the command fails or its output can't be read, or
    ///   `CancellationError` if the task is cancelled.
    func result<Value: Decodable & Sendable>(
        of arguments: [String], as _: Value.Type = Value.self, input: Data? = nil,
        onEvent: @Sendable (Event) async -> Void = { _ in }
    ) async throws -> Value {
        try Task.checkCancellation()
        let process = Process()
        process.executableURL = executable
        process.arguments = ["--json", "--network", network.rawValue] + arguments
        let stdin: Pipe? = input == nil ? nil : Pipe()
        process.standardInput = stdin ?? FileHandle.nullDevice
        let output = Pipe()
        process.standardOutput = output
        let (exitStatuses, exited) = AsyncStream.makeStream(
            of: Int32.self, bufferingPolicy: .bufferingNewest(1))
        // Whether the process has exited. Once it has, its ID may be reused, so it is no
        // longer signalled.
        let hasExited = OSAllocatedUnfairLock(initialState: false)
        process.terminationHandler = { process in
            hasExited.withLock { $0 = true }
            exited.yield(process.terminationStatus)
            exited.finish()
        }
        do {
            try process.run()
        } catch {
            throw CLIError.couldNotStart(error.localizedDescription)
        }
        if let stdin, let input {
            writeInput(input, to: stdin.fileHandleForWriting)
        }
        // The process itself isn't Sendable, so the cancellation handler kills it by ID.
        let processID = process.processIdentifier

        let (final, exitStatus) = try await withTaskCancellationHandler {
            let final: Event?
            do {
                final = try await finalEvent(in: output.fileHandleForReading, onEvent: onEvent)
            } catch {
                // Don't leave a process running whose output nobody reads.
                kill(processID, SIGTERM, unless: hasExited)
                for await _ in exitStatuses {}
                throw error
            }
            var exitStatus: Int32 = -1
            for await status in exitStatuses {
                exitStatus = status
            }
            return (final, exitStatus)
        } onCancel: {
            kill(processID, SIGTERM, unless: hasExited)
        }
        try Task.checkCancellation()

        switch final {
        case .result(let line):
            guard let value = try? JSONDecoder().decode(Value.self, from: line) else {
                throw CLIError.unreadableOutput
            }
            return value
        case .error(let code, let message, let word):
            throw CLIError.command(code: code, message: message, word: word)
        case .openURL, .status, .recoveryPhrase, .other, nil:
            throw CLIError.noFinalEvent(exitStatus: exitStatus)
        }
    }

    /// Runs the command `arguments`, which sends events until it is stopped, as
    /// `status --watch` does, and hands each event to `onEvent` as it arrives. The next line
    /// isn't read until it returns.
    ///
    /// It runs until the calling task is cancelled, which kills the CLI's process, waits for
    /// it to exit, and then throws `CancellationError`.
    ///
    /// - Throws: `CancellationError` once the task is cancelled, or a ``CLIError`` if the
    ///   command stops by itself: with an `error` event, by exiting, or with a `result`,
    ///   which a command that runs until it is stopped never sends.
    func watch(
        _ arguments: [String], onEvent: @Sendable (Event) async -> Void
    ) async throws -> Never {
        _ = try await result(of: arguments, as: UnreadResult.self, onEvent: onEvent)
        throw CLIError.unreadableOutput
    }

    /// Reads events from `output` until it closes, hands those before the final one to
    /// `onEvent`, and returns the final one, if any.
    private func finalEvent(
        in output: FileHandle, onEvent: @Sendable (Event) async -> Void
    ) async throws -> Event? {
        var final: Event?
        do {
            for try await line in output.bytes.lines {
                let event = try Event(line: line)
                guard event.isFinal else {
                    if final == nil {
                        await onEvent(event)
                    }
                    continue
                }
                // A command ends with exactly one final event.
                guard final == nil else { throw CLIError.unreadableOutput }
                final = event
            }
        } catch let error as CLIError {
            throw error
        } catch {
            // Cancelled while waiting, or stdout couldn't be read.
            try Task.checkCancellation()
            throw CLIError.unreadableOutput
        }
        return final
    }
}

/// Writes `input` to a command's stdin, and closes it so the command reads to its end.
///
/// A command may exit without reading its stdin, as `recover` does on a Mac that isn't
/// signed in. Its own `error` event says why, so a failed write is left at that, and is kept
/// from raising SIGPIPE, which would end the App.
private func writeInput(_ input: Data, to stdin: FileHandle) {
    _ = fcntl(stdin.fileDescriptor, F_SETNOSIGPIPE, 1)
    try? stdin.write(contentsOf: input)
    try? stdin.close()
}

/// Sends `signal` to process `processID`, unless `hasExited` says it has exited.
private func kill(
    _ processID: pid_t, _ signal: Int32, unless hasExited: OSAllocatedUnfairLock<Bool>
) {
    hasExited.withLock { exited in
        if exited == false {
            _ = Darwin.kill(processID, signal)
        }
    }
}
