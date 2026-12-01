import Foundation

public enum LeaveReason: Equatable, Sendable {
    case quit
    case signOut
    case logOut
    case restart
    case shutDown

    public init(_ request: LogoutRequest) {
        self =
            switch request {
            case .logOut: .logOut
            case .restart: .restart
            case .shutDown: .shutDown
            }
    }

    var endsTheSession: Bool {
        switch self {
        case .logOut, .restart, .shutDown: true
        case .quit, .signOut: false
        }
    }
}

public struct UploadWait: Equatable, Sendable {
    public internal(set) var reason: LeaveReason
    public let driveIDs: [String]
    public internal(set) var isDiscarding = false
    var hasShownWindow = false
}

public struct UploadWaitRow: Equatable, Sendable, Identifiable {
    public enum State: Equatable, Sendable {
        case uploading
        case uploaded
        case notUploaded
    }

    public let id: String
    public let name: String
    public let detail: String
    public let state: State

    public init(id: String, name: String, detail: String, state: State) {
        self.id = id
        self.name = name
        self.detail = detail
        self.state = state
    }
}

extension MenuModel {
    public static let discardGrace = Duration.seconds(2)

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

    private func endTheWait() {
        endWait?.resume()
        endWait = nil
    }

    public func showUploadWait() {
        guard uploadWait != nil else { return }
        uploadWait?.hasShownWindow = true
        uploadWaitWindowRequests += 1
    }

    func showUploadWaitOnceUploading() {
        guard let wait = uploadWait, !wait.hasShownWindow, showsBadge else { return }
        showUploadWait()
    }

    /// Gives up on what is left to upload, which is lost, and ends the wait within
    /// `discardGrace`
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

    private func byName(_ a: String, _ b: String) -> Bool {
        name(of: a).localizedStandardCompare(name(of: b)) == .orderedAscending
    }
}

extension MenuModel {
    public var uploadWaitTitle: String {
        switch uploadWait?.reason {
        case .quit, nil: String(localized: "Uploading before quitting")
        case .signOut: String(localized: "Uploading before signing out")
        case .logOut: String(localized: "Uploading before logging out")
        case .restart: String(localized: "Uploading before restarting")
        case .shutDown: String(localized: "Uploading before shutting down")
        }
    }

    public var uploadWaitLead: String {
        switch uploadWait?.reason {
        case .quit, nil:
            String(localized: "slashfs quits by itself once every Drive has uploaded its changes.")
        case .signOut:
            String(localized: "slashfs signs you out by itself once every Drive has uploaded its changes.")
        case .logOut:
            String(localized: "Your Mac logs out once every Drive has uploaded its changes.")
        case .restart:
            String(localized: "Your Mac restarts once every Drive has uploaded its changes.")
        case .shutDown:
            String(localized: "Your Mac shuts down once every Drive has uploaded its changes.")
        }
    }

    public var uploadWaitRows: [UploadWaitRow] {
        (uploadWait?.driveIDs ?? []).map { id in
            let (detail, state) = waitStatus(of: mounts[id])
            return UploadWaitRow(id: id, name: name(of: id), detail: detail, state: state)
        }
    }

    public var leaveAnywayButton: String {
        switch uploadWait?.reason {
        case .quit, nil: String(localized: "Quit Anyway…")
        case .signOut: String(localized: "Sign Out Anyway…")
        case .logOut: String(localized: "Log Out Anyway…")
        case .restart: String(localized: "Restart Anyway…")
        case .shutDown: String(localized: "Shut Down Anyway…")
        }
    }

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

    var waitEntries: [MenuEntry] {
        guard let wait = uploadWait else { return [] }
        let text =
            switch wait.reason {
            case .quit: String(localized: "Quitting once everything is uploaded…")
            case .signOut: String(localized: "Signing out once everything is uploaded…")
            case .logOut: String(localized: "Logging out once everything is uploaded…")
            case .restart: String(localized: "Restarting once everything is uploaded…")
            case .shutDown: String(localized: "Shutting down once everything is uploaded…")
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
