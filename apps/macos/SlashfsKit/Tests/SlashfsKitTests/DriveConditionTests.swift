import Foundation
import Testing

@testable import SlashfsKit

/// What a mounted Drive is doing, in the plain words the menu shows.
struct DriveConditionTests {
    @Test func eachReportOfACommitIsReadInPlainWords() throws {
        let lines = try String(contentsOf: Recording.statusWatchCommit.url, encoding: .utf8)
            .split(separator: "\n")

        let reports = try lines.map { line -> DriveStatus? in
            guard case .status(let drives) = try Event(line: String(line)) else { return nil }
            return drives.first?.status
        }

        #expect(reports.map(\.?.condition) == [.mounted, .committing, .mounted])
        #expect(reports.map(\.?.pendingBytes) == [1_572_864, 1_572_864, 0])
        #expect(reports.last??.lastCommit != nil)
    }

    /// A report of Drive "Drive" with nothing Pending, and these flags.
    private static func report(
        readOnly: Bool = false, committing: Bool = false, blocked: Bool = false,
        error: String? = nil
    ) -> DriveStatus {
        DriveStatus(
            name: "Drive", isReadOnly: readOnly, pendingBytes: 0, isPending: false,
            isCommitting: committing, isBlocked: blocked, lastCommit: nil, lastError: error)
    }

    @Test(arguments: [
        (report(), DriveCondition.mounted),
        (report(readOnly: true, committing: true), .readOnly),
        (report(committing: true, error: "storage error: offline"), .committing),
        (report(error: "storage error: offline"), .retrying(error: "storage error: offline")),
        (report(readOnly: true, blocked: true, error: "lease lost"), .blocked(reason: "lease lost")),
    ])
    func aDrivesConditionPutsWhatTheUserMostNeedsToKnowFirst(
        report: DriveStatus, condition: DriveCondition
    ) {
        #expect(report.condition == condition)
    }

    @Test func aBlockedDriveWithNoErrorSaysAnotherCommitMovedTheHead() {
        let status = DriveStatus(
            name: "Drive", isReadOnly: false, pendingBytes: 0, isPending: true,
            isCommitting: false, isBlocked: true, lastCommit: nil, lastError: nil)

        #expect(status.condition == .blocked(reason: "another Commit moved the Drive's Head"))
    }
}
