import Foundation

public struct Notice: Equatable, Sendable, Identifiable {
    /// A newer notice with the same ID replaces the older one
    public let id: String
    public let title: String
    public let body: String

    public init(id: String, title: String, body: String) {
        self.id = id
        self.title = title
        self.body = body
    }
}

extension MenuModel {
    /// How long the Drives get to upload when the app can't wait, as after a SIGTERM. launchd
    /// kills the app 50 s after one
    public static let quitDeadline = Duration.seconds(45)

    /// Quits, giving up on what is left to upload after `budget`. The Client keeps a record
    /// of what it gave up on, which the next start tells the user about
    public func quit(within budget: Duration) async {
        client?.giveUpPendingAfter(within: budget.timeInterval)
        await quitting().value
    }

    func quitting(_ reason: LeaveReason = .quit) -> Task<Void, Never> {
        if quitTask == nil || reason.endsTheSession {
            quitReason = reason
        }
        uploadWait?.reason = quitReason
        if let quitTask { return quitTask }
        isQuitting = true
        let task = Task {
            if let leaving = self.leaving {
                await leaving.value
            } else {
                await self.waitForUploads(self.quitReason)
            }
        }
        quitTask = task
        return task
    }

    func tellLostChanges(in list: DriveList, with client: any SlashfsClient) async {
        let drives = list.drives
            .filter { !toldLostChanges.contains($0.id) }
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        for drive in drives {
            let lost: UInt64?
            do {
                lost = try await client.takeLostPending(driveId: drive.id)
            } catch {
                continue
            }
            toldLostChanges.insert(drive.id)
            if let lost {
                notify(lostChangesNotice(drive, bytes: lost))
            }
        }
    }

    private func lostChangesNotice(_ drive: DriveInfo, bytes: UInt64) -> Notice {
        Notice(
            id: "lost-\(drive.id)",
            title: String(localized: "Changes to \(drive.name) weren’t uploaded"),
            body: bytes > 0
                ? String(
                    localized: "\(format.size(bytes)) of changes were lost when slashfs stopped before uploading them.")
                : String(
                    localized:
                        "Changes to file names or folders were lost when slashfs stopped before uploading them."))
    }
}

extension Duration {
    public var timeInterval: TimeInterval {
        let (seconds, attoseconds) = components
        return TimeInterval(seconds) + TimeInterval(attoseconds) / 1e18
    }
}
