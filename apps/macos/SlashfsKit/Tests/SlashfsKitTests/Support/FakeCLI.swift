import Foundation

/// A fake `slashfs`: a shell script that writes a recorded event stream to stdout, then
/// ends. It keeps the arguments it was last run with and its process ID, and is deleted
/// with this value.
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
    private let processIDFile: URL

    /// A fake that replays `status-empty.jsonl` and exits successfully.
    init() throws {
        folder = FileManager.default.temporaryDirectory
            .appending(path: "fake-slashfs-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        executable = folder.appending(path: "slashfs")
        argumentsFile = folder.appending(path: "arguments")
        processIDFile = folder.appending(path: "pid")
        try replay(.statusEmpty)
    }

    deinit {
        try? FileManager.default.removeItem(at: folder)
    }

    /// From the next run on, writes `recording`, or nothing if it is `nil`, then ends as
    /// `ending` says.
    func replay(_ recording: Recording?, then ending: Ending = .exit(0)) throws {
        // The process ID is written last, so a test that sees it sees the arguments too.
        var script = """
            #!/bin/sh
            printf '%s\\n' "$@" > '\(argumentsFile.path)'
            echo $$ > '\(processIDFile.path)'

            """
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
        try script.write(to: executable, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes(
            [.posixPermissions: 0o755], ofItemAtPath: executable.path)
    }

    /// Whether the fake has been run.
    var hasRun: Bool {
        FileManager.default.fileExists(atPath: processIDFile.path)
    }

    /// The arguments the fake was last run with.
    func arguments() throws -> [String] {
        let written = try String(contentsOf: argumentsFile, encoding: .utf8)
        return written.split(separator: "\n").map(String.init)
    }

    /// Whether the fake's last process is still running.
    func isRunning() throws -> Bool {
        let written = try String(contentsOf: processIDFile, encoding: .utf8)
        guard let processID = pid_t(written.trimmingCharacters(in: .whitespacesAndNewlines))
        else { return false }
        // Signal 0 checks that the process exists without signalling it.
        return kill(processID, 0) == 0
    }
}
