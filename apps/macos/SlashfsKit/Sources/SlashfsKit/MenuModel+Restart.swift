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

// MARK: - Starting after a crash, and logout

extension MenuModel {
    /// How long the Drives have to upload what they have left at logout, restart or shut
    /// down, from the moment macOS asks the app to quit (SPEC §5.7). launchd kills the app
    /// about 52 s after that, which leaves time to let go of the Writer Leases.
    public static let logoutUploadTime = Duration.seconds(45)

    /// Quits as the Mac logs out, restarts or shuts down (SPEC §5.7). Every Drive unmounts
    /// and has `budget` to upload what it has left. After that the Client gives up on it
    /// and keeps a record of it, which the next start tells the user about. Nothing asks
    /// the user anything. A Quit, Sign Out or Remove This Mac already waiting ends the same
    /// way, by the same deadline.
    public func quitForLogout(within budget: Duration) async {
        client?.giveUpPendingAfter(within: budget.timeInterval)
        await quitting().value
    }

    /// The Quit that is running, started if none is. Quit, logout and Sign Out all wait for
    /// the same one.
    func quitting() -> Task<Void, Never> {
        if let quitTask { return quitTask }
        isQuitting = true
        let task = Task {
            if let leaving = self.leaving {
                self.uploadWait?.reason = .quit
                await leaving.value
            } else {
                await self.waitForUploads(.quit)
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
