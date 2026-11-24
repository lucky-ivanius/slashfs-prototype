import Foundation

/// Something the app tells the user in a notification, since it writes no log file (SPEC
/// §5.7).
public struct Notice: Equatable, Sendable, Identifiable {
    /// Tells this notice from others, so a newer one about the same thing replaces it.
    public let id: String
    /// What happened, in a line.
    public let title: String
    /// What it means for the user.
    public let body: String

    public init(id: String, title: String, body: String) {
        self.id = id
        self.title = title
        self.body = body
    }
}

// MARK: - Starting after a crash, and quitting by a deadline

extension MenuModel {
    /// How long the Drives have to upload what they have left when the app can't wait for
    /// them (SPEC §5.7): from a SIGTERM, which `launchctl bootout`, `sudo shutdown` and MDM
    /// send with no Apple Event before it, or from a logout, restart or shutdown that goes on
    /// because nothing was left to upload. launchd kills the app 50 s after a SIGTERM, which
    /// leaves the Client time to finish unmounting the Drives.
    public static let quitDeadline = Duration.seconds(45)

    /// Quits, giving every Drive `budget` to upload what it has left. After that the Client
    /// gives up on it and keeps a record of it, which the next start tells the user about.
    /// A wait already running, a stopped logout's included, ends the same way, by the same
    /// deadline, and keeps its words.
    public func quit(within budget: Duration) async {
        client?.giveUpPendingAfter(within: budget.timeInterval)
        await quitting().value
    }

    /// The Quit that is running, started if none is, for `reason`. Quit, logout and Sign Out
    /// all wait for the same one. A logout, restart or shutdown words the wait after itself,
    /// even one that Sign Out or another request started, and a Quit after it keeps those
    /// words, since the Mac still goes on once the app quits.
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

    /// Tells the user, once per Drive, what it lost when the app last stopped before
    /// uploading it: at logout, after a crash during a Quit, or when another writer moved
    /// the Drive on meanwhile.
    func tellLostChanges(in list: DriveList, with client: any SlashfsClient) async {
        let drives = list.drives
            .filter { !toldLostChanges.contains($0.id) }
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        for drive in drives {
            let lost: UInt64?
            do {
                lost = try await client.takeLostPending(driveId: drive.id)
            } catch {
                // A record that can't be read is asked for again at the next listing.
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
    /// The duration in seconds, as Foundation counts time.
    public var timeInterval: TimeInterval {
        let (seconds, attoseconds) = components
        return TimeInterval(seconds) + TimeInterval(attoseconds) / 1e18
    }
}
