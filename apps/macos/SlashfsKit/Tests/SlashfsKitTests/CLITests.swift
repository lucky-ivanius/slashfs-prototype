import Foundation
import Testing

@testable import SlashfsKit

/// What the module that runs the CLI does beyond reading a status.
struct CLITests {
    let fake: FakeCLI

    init() throws {
        fake = try FakeCLI()
    }

    @Test(.timeLimit(.minutes(1)))
    func cancellingACommandKillsItsProcess() async throws {
        try fake.replay(nil, then: .hang)
        let cli = CLI(executable: fake.executable, network: .galileo)
        let command = Task { try await cli.result(of: ["status"], as: StatusResult.self) }
        while fake.hasRun == false {
            try await Task.sleep(for: .milliseconds(10))
        }

        command.cancel()

        await #expect(throws: CancellationError.self) { try await command.value }
        #expect(try fake.isRunning() == false)
    }

    @Test func aCLIThatCannotBeStartedFails() async {
        let cli = CLI(executable: URL(filePath: "/nonexistent/slashfs"), network: .galileo)

        do {
            _ = try await cli.result(of: ["status"], as: StatusResult.self)
            Issue.record("a CLI that doesn't exist ran")
        } catch {
            guard case .couldNotStart? = error as? CLIError else {
                Issue.record("unexpected error: \(error)")
                return
            }
        }
    }

    @Test(arguments: ["file:///System/Applications/Calculator.app", "x-apple.systempreferences:", ""])
    func anOpenURLEventForAnythingButAWebPageIsRefused(url: String) {
        let line = #"{"v":1,"event":"open_url","url":"\#(url)"}"#

        #expect(throws: CLIError.unreadableOutput) { try Event(line: line) }
    }

    @Test func theRefusalOfAnUnknownVersionSaysWhichVersionItWas() {
        let message = CLIError.unsupportedVersion(2).localizedDescription

        #expect(message.contains("version 2"))
    }
}
