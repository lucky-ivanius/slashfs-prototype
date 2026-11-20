import Foundation

/// Why the app unmounts every Drive and waits until each has uploaded what it had left
/// (SPEC §5.8). The wait window words itself after it.
public enum LeaveReason: Equatable, Sendable {
    case quit
    case signOut
    case removeThisMac
}

/// The wait while every Drive unmounts and uploads what it had left, before the app quits,
/// signs out or removes this Mac.
public struct UploadWait: Equatable, Sendable {
    /// What the app does once the wait is over. Quitting while signing out turns it to
    /// ``LeaveReason/quit``.
    public internal(set) var reason: LeaveReason
    /// The Drives mounted when the wait began, by Drive ID.
    public let driveIDs: [String]
    /// Whether the user chose to go on anyway, giving up on what is left.
    public internal(set) var isDiscarding = false
}

/// One Drive in the wait window, and what it has left.
public struct UploadWaitRow: Equatable, Sendable, Identifiable {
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
    public let name: String
    /// What it has left, in a few words.
    public let detail: String
    public let state: State

    public init(id: String, name: String, detail: String, state: State) {
        self.id = id
        self.name = name
        self.detail = detail
        self.state = state
    }
}

/// A warning before something that can't be undone: its title, what it costs, and the
/// buttons that go on and that don't.
public struct Warning: Equatable, Sendable {
    public let title: String
    public let message: String
    public let confirm: String
    public let cancel: String

    public init(title: String, message: String, confirm: String, cancel: String) {
        self.title = title
        self.message = message
        self.confirm = confirm
        self.cancel = cancel
    }
}

// MARK: - Waiting for uploads

extension MenuModel {
    /// Unmounts every Drive and waits until each has uploaded what it had left, or until
    /// ``leaveAnyway()`` gives up on it. The wait window shows meanwhile if anything is
    /// left to upload. Quit, Sign Out and Remove This Mac all wait here. No Drive can mount
    /// from now on, until the caller says so.
    func waitForUploads(_ reason: LeaveReason) async {
        guard let client else { return }
        isUnmountingAll = true
        let ids = mounts.values.filter { !$0.isOver }.map(\.driveId)
        uploadWait = UploadWait(reason: reason, driveIDs: ids.sorted(by: byName))
        if showsBadge {
            showUploadWait()
        }
        await client.unmountAll()
        uploadWait = nil
    }

    /// Asks the app to show the wait window, as when the wait begins with something left to
    /// upload.
    public func showUploadWait() {
        guard uploadWait != nil else { return }
        uploadWaitWindowRequests += 1
    }

    /// Gives up on what the Drives have left to upload, once the user has confirmed
    /// ``leaveAnywayWarning``, so the wait ends at once. What was left is lost.
    public func leaveAnyway() {
        guard let client, var wait = uploadWait, !wait.isDiscarding else { return }
        wait.isDiscarding = true
        uploadWait = wait
        client.discardPending()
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
            }
        return [.button(text, .showUploadWait)]
    }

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
