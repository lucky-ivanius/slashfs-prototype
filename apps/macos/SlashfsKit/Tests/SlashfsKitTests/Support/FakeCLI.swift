import Foundation

/// A fake `slashfs`: a shell script that writes a recorded event stream to stdout, then
/// ends. It keeps the arguments it was last run with, every run's arguments, what it read on
/// stdin, and its process ID, and is deleted with this value.
///
/// A run with `--watch` replays its own recording, set with ``replayWatch(_:then:)``, so a
/// test can watch the status and read it in turn.
final class FakeCLI {
    /// How the fake ends once it has written its recording.
    enum Ending {
        /// It exits with this status.
        case exit(Int32)
        /// It keeps running, with stdout open, until it is killed.
        case hang
    }

    let executable: URL
    private let folder: URL
    private let argumentsFile: URL
    private let inputFile: URL
    private let runsFile: URL
    private let processIDFile: URL
    private let watchProcessIDFile: URL
    private let watchScript: URL

    /// A fake that replays `status-empty.jsonl` and exits successfully, and replays nothing
    /// and keeps running for a watch.
    init() throws {
        folder = FileManager.default.temporaryDirectory
            .appending(path: "fake-slashfs-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        executable = folder.appending(path: "slashfs")
        argumentsFile = folder.appending(path: "arguments")
        inputFile = folder.appending(path: "input")
        runsFile = folder.appending(path: "runs")
        processIDFile = folder.appending(path: "pid")
        watchProcessIDFile = folder.appending(path: "watch-pid")
        watchScript = folder.appending(path: "watch.sh")
        try replayWatch(nil, then: .hang)
        try replay(.statusEmpty)
    }

    deinit {
        try? FileManager.default.removeItem(at: folder)
    }

    /// From the next run on, writes `recording`, or nothing if it is `nil`, then ends as
    /// `ending` says. A run with `--watch` does what ``replayWatch(_:then:)`` said instead.
    func replay(_ recording: Recording?, then ending: Ending = .exit(0)) throws {
        // The process ID is written last, so a test that sees it sees the arguments too.
        let script = """
            #!/bin/sh
            printf '%s\\n' "$@" > '\(argumentsFile.path)'
            printf '%s\\t' "$@" >> '\(runsFile.path)'
            printf '\\n' >> '\(runsFile.path)'
            for argument in "$@"; do
              if [ "$argument" = --watch ]; then
                exec /bin/sh '\(watchScript.path)'
              fi
            done
            cat > '\(inputFile.path)'
            echo $$ > '\(processIDFile.path)'

            """ + Self.body(recording, ending)
        try write(script, to: executable)
    }

    /// From the next run on, a run with `--watch` writes `recording`, or nothing if it is
    /// `nil`, then ends as `ending` says.
    func replayWatch(_ recording: Recording?, then ending: Ending) throws {
        let script = "echo $$ > '\(watchProcessIDFile.path)'\n" + Self.body(recording, ending)
        try write(script, to: watchScript)
    }

    /// Whether the fake has been run.
    var hasRun: Bool {
        FileManager.default.fileExists(atPath: processIDFile.path)
            || FileManager.default.fileExists(atPath: watchProcessIDFile.path)
    }

    /// The arguments the fake was last run with.
    func arguments() throws -> [String] {
        let written = try String(contentsOf: argumentsFile, encoding: .utf8)
        return written.split(separator: "\n").map(String.init)
    }

    /// What the fake's last run that didn't watch read on stdin, to its end.
    func input() throws -> String {
        try String(contentsOf: inputFile, encoding: .utf8)
    }

    /// The arguments of every run so far, in order.
    func runs() throws -> [[String]] {
        guard FileManager.default.fileExists(atPath: runsFile.path) else { return [] }
        let written = try String(contentsOf: runsFile, encoding: .utf8)
        return written.split(separator: "\n").map { line in
            line.split(separator: "\t").map(String.init)
        }
    }

    /// Whether the fake's last process that didn't watch is still running.
    func isRunning() throws -> Bool {
        try Self.isRunning(processIDIn: processIDFile)
    }

    /// Whether the fake's last process that watched is still running.
    func isWatching() throws -> Bool {
        guard FileManager.default.fileExists(atPath: watchProcessIDFile.path) else {
            return false
        }
        return try Self.isRunning(processIDIn: watchProcessIDFile)
    }

    private static func isRunning(processIDIn file: URL) throws -> Bool {
        let written = try String(contentsOf: file, encoding: .utf8)
        guard let processID = pid_t(written.trimmingCharacters(in: .whitespacesAndNewlines))
        else { return false }
        // Signal 0 checks that the process exists without signalling it.
        return kill(processID, 0) == 0
    }

    /// The end of a script that writes `recording` and ends as `ending` says.
    private static func body(_ recording: Recording?, _ ending: Ending) -> String {
        var script = ""
        if let recording {
            script += "cat '\(recording.url.path)'\n"
        }
        switch ending {
        case .exit(let status):
            script += "exit \(status)\n"
        case .hang:
            // `exec` keeps the process ID, and killing that process closes stdout.
            script += "exec sleep 600\n"
        }
        return script
    }

    private func write(_ script: String, to url: URL) throws {
        try script.write(to: url, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
    }
}
