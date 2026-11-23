import Foundation

/// Why the app unmounts every Drive and waits until each has uploaded what it had left
/// (SPEC §5.7, §5.8). The wait window words itself after it.
public enum LeaveReason: Equatable, Sendable {
    /// The app quits.
    case quit
    /// This Mac signs out, keeping the Master Key.
    case signOut
    /// This Mac signs out and deletes the Master Key ("Remove This Mac…").
    case removeThisMac
    /// The app quits, and the Mac then logs out.
    case logOut
    /// The app quits, and the Mac then restarts.
    case restart
    /// The app quits, and the Mac then shuts down.
    case shutDown

    /// The reason for quitting before `request` goes on.
    public init(_ request: LogoutRequest) {
        self =
            switch request {
            case .logOut: .logOut
            case .restart: .restart
            case .shutDown: .shutDown
            }
    }

    /// Whether the Mac logs out, restarts or shuts down once the app has quit.
    var endsTheSession: Bool {
        switch self {
        case .logOut, .restart, .shutDown: true
        case .quit, .signOut, .removeThisMac: false
        }
    }
}

/// The wait while every Drive unmounts and uploads what it had left, before the app quits,
/// signs out or removes this Mac, or before the Mac logs out, restarts or shuts down.
public struct UploadWait: Equatable, Sendable {
    /// What the app does once the wait is over. Quitting while signing out turns it to
    /// ``LeaveReason/quit``, and a logout, restart or shutdown turns any wait to itself.
    public internal(set) var reason: LeaveReason
    /// The Drives mounted when the wait began, by Drive ID.
    public let driveIDs: [String]
    /// Whether the user chose to go on anyway, giving up on what is left.
    public internal(set) var isDiscarding = false
    /// Whether the wait window was asked for, so it is asked for once by itself.
    var hasShownWindow = false
}

/// One Drive in the wait window, and what it has left.
public struct UploadWaitRow: Equatable, Sendable, Identifiable {
    /// Where the Drive's upload stands, for the row's icon.
    public enum State: Equatable, Sendable {
        /// It still uploads, or unmounts.
        case uploading
        /// It has nothing left to upload.
        case uploaded
        /// It stopped with changes it couldn't upload.
        case notUploaded
    }

    /// The Drive's ID.
    public let id: String
    /// The Drive's name.
    public let name: String
    /// What it has left, in a few words.
    public let detail: String
    /// Where its upload stands.
    public let state: State

    /// A row for Drive `id`, called `name`.
    public init(id: String, name: String, detail: String, state: State) {
        self.id = id
        self.name = name
        self.detail = detail
        self.state = state
    }
}

// MARK: - Waiting for uploads

extension MenuModel {
    /// How long "… Anyway" lets the Client let go of the Writer Leases before the wait ends
    /// without it. Offline, letting go waits for a Coordinator it can't reach; the leases then
    /// expire by themselves.
    public static let discardGrace = Duration.seconds(2)

    /// Unmounts every Drive and waits until each has uploaded what it had left, or until
    /// ``leaveAnyway()`` gives up on it. The wait window shows meanwhile if anything is
    /// left to upload. Quit, Sign Out, Remove This Mac and a stopped logout all wait here. No
    /// Drive can mount from now on, until the caller says so.
    func waitForUploads(_ reason: LeaveReason) async {
        guard let client else { return }
        isUnmountingAll = true
        let ids = mounts.values.filter { !$0.isOver }.map(\.driveId)
        unmountedHere.formUnion(ids)
        uploadWait = UploadWait(reason: reason, driveIDs: ids.sorted(by: byName))
        showUploadWaitOnceUploading()
        waits += 1
        await withCheckedContinuation { continuation in
            endWait = continuation
            Task {
                await client.unmountAll()
                self.endTheWait()
            }
        }
        uploadWait = nil
    }

    /// Lets the running wait for uploads return, once.
    private func endTheWait() {
        endWait?.resume()
        endWait = nil
    }

    /// Asks the app to show the wait window, as the menu does while the app waits.
    public func showUploadWait() {
        guard uploadWait != nil else { return }
        uploadWait?.hasShownWindow = true
        uploadWaitWindowRequests += 1
    }

    /// Asks for the wait window once something is left to upload: when the wait begins, or
    /// when an unmount hands a Drive writes the Mac still held. A wait with nothing to
    /// upload ends without a window.
    func showUploadWaitOnceUploading() {
        guard let wait = uploadWait, !wait.hasShownWindow, showsBadge else { return }
        showUploadWait()
    }

    /// Gives up on what the Drives have left to upload, once the user has confirmed
    /// ``leaveAnywayWarning``, so the wait ends at once. What was left is lost.
    public func leaveAnyway() {
        guard let client, var wait = uploadWait, !wait.isDiscarding else { return }
        wait.isDiscarding = true
        uploadWait = wait
        client.discardPending()
        let discarded = waits
        Task {
            try? await Task.sleep(for: Self.discardGrace)
            if waits == discarded { endTheWait() }
        }
    }

    /// Whether Drive `a` sorts before Drive `b`, by name as Finder sorts them.
    private func byName(_ a: String, _ b: String) -> Bool {
        name(of: a).localizedStandardCompare(name(of: b)) == .orderedAscending
    }
}

// MARK: - The wait window's words

extension MenuModel {
    /// The wait window's heading.
    public var uploadWaitTitle: String {
        switch uploadWait?.reason {
        case .quit, nil: String(localized: "Uploading before quitting")
        case .signOut: String(localized: "Uploading before signing out")
        case .removeThisMac: String(localized: "Uploading before removing this Mac")
        case .logOut: String(localized: "Uploading before logging out")
        case .restart: String(localized: "Uploading before restarting")
        case .shutDown: String(localized: "Uploading before shutting down")
        }
    }

    /// What happens once the wait is over, under the heading.
    public var uploadWaitLead: String {
        switch uploadWait?.reason {
        case .quit, nil:
            String(localized: "slashfs quits by itself once every Drive has uploaded its changes.")
        case .signOut:
            String(localized: "slashfs signs you out by itself once every Drive has uploaded its changes.")
        case .removeThisMac:
            String(localized: "slashfs removes this Mac by itself once every Drive has uploaded its changes.")
        case .logOut:
            String(localized: "Your Mac logs out once every Drive has uploaded its changes.")
        case .restart:
            String(localized: "Your Mac restarts once every Drive has uploaded its changes.")
        case .shutDown:
            String(localized: "Your Mac shuts down once every Drive has uploaded its changes.")
        }
    }

    /// Each Drive mounted when the wait began, by name, with what it has left.
    public var uploadWaitRows: [UploadWaitRow] {
        (uploadWait?.driveIDs ?? []).map { id in
            let (detail, state) = waitStatus(of: mounts[id])
            return UploadWaitRow(id: id, name: name(of: id), detail: detail, state: state)
        }
    }

    /// The button that goes on without waiting, after ``leaveAnywayWarning``.
    public var leaveAnywayButton: String {
        switch uploadWait?.reason {
        case .quit, nil: String(localized: "Quit Anyway…")
        case .signOut: String(localized: "Sign Out Anyway…")
        case .removeThisMac: String(localized: "Remove Anyway…")
        case .logOut: String(localized: "Log Out Anyway…")
        case .restart: String(localized: "Restart Anyway…")
        case .shutDown: String(localized: "Shut Down Anyway…")
        }
    }

    /// What going on without waiting loses, while the app waits.
    public var leaveAnywayWarning: Warning? {
        guard let wait = uploadWait else { return nil }
        let left = wait.driveIDs.compactMap { mounts[$0] }.filter(\.pending)
        let names = left.map { name(of: $0.driveId) }.formatted(.list(type: .and).locale(format.locale))
        let bytes = left.reduce(UInt64(0)) { $0 + $1.pendingBytes }
        let lost =
            if left.isEmpty {
                String(localized: "Anything not yet uploaded is lost, and this can’t be undone.")
            } else if bytes > 0 {
                String(
                    localized:
                        "\(format.size(bytes)) of changes on \(names) haven’t been uploaded. They’ll be lost, and this can’t be undone."
                )
            } else {
                String(
                    localized: "Changes on \(names) haven’t been uploaded. They’ll be lost, and this can’t be undone.")
            }
        let cancel = String(localized: "Keep Waiting")
        return switch wait.reason {
        case .quit:
            Warning(
                title: String(localized: "Quit without uploading?"), message: lost,
                confirm: String(localized: "Quit Anyway"), cancel: cancel)
        case .signOut:
            Warning(
                title: String(localized: "Sign out without uploading?"), message: lost,
                confirm: String(localized: "Sign Out Anyway"), cancel: cancel)
        case .removeThisMac:
            Warning(
                title: String(localized: "Remove this Mac without uploading?"), message: lost,
                confirm: String(localized: "Remove Anyway"), cancel: cancel)
        case .logOut:
            Warning(
                title: String(localized: "Log out without uploading?"), message: lost,
                confirm: String(localized: "Log Out Anyway"), cancel: cancel)
        case .restart:
            Warning(
                title: String(localized: "Restart without uploading?"), message: lost,
                confirm: String(localized: "Restart Anyway"), cancel: cancel)
        case .shutDown:
            Warning(
                title: String(localized: "Shut down without uploading?"), message: lost,
                confirm: String(localized: "Shut Down Anyway"), cancel: cancel)
        }
    }

    /// What the menu says while the app waits, under the top line.
    var waitEntries: [MenuEntry] {
        guard let wait = uploadWait else { return [] }
        let text =
            switch wait.reason {
            case .quit: String(localized: "Quitting once everything is uploaded…")
            case .signOut: String(localized: "Signing out once everything is uploaded…")
            case .removeThisMac: String(localized: "Removing this Mac once everything is uploaded…")
            case .logOut: String(localized: "Logging out once everything is uploaded…")
            case .restart: String(localized: "Restarting once everything is uploaded…")
            case .shutDown: String(localized: "Shutting down once everything is uploaded…")
            }
        return [.button(text, .showUploadWait)]
    }

    /// What a Drive's row says, and its icon, from its mount's last report.
    private func waitStatus(of report: MountReport?) -> (String, UploadWaitRow.State) {
        guard let report else {
            return (String(localized: "Nothing left to upload"), .uploaded)
        }
        if case .failed = report.state, report.pending || report.pendingBytes > 0 {
            return (String(localized: "Couldn’t upload its changes"), .notUploaded)
        }
        if report.isOver {
            return (String(localized: "Nothing left to upload"), .uploaded)
        }
        if report.pendingBytes > 0 {
            return (String(localized: "\(format.size(report.pendingBytes)) left to upload"), .uploading)
        }
        if report.pending {
            return (String(localized: "Uploading changes…"), .uploading)
        }
        return (String(localized: "Unmounting…"), .uploading)
    }
}
