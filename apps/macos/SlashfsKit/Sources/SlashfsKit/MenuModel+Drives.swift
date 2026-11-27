import Foundation

/// Whether the account's Drives are listed.
public enum DrivesState: Equatable, Sendable {
    /// Not signed in, or not asked yet.
    case notListed
    /// Asking the Client.
    case listing
    /// The Drives this Mac sees.
    case listed(DriveList)
    /// The Client couldn't list them. It holds the Client's detail.
    case failed(String)
}

/// How the menu writes sizes and times.
public struct MenuFormat: Sendable {
    public var locale: Locale
    public var timeZone: TimeZone

    public init(locale: Locale, timeZone: TimeZone) {
        self.locale = locale
        self.timeZone = timeZone
    }

    /// The user's own.
    public static var current: MenuFormat {
        MenuFormat(locale: .autoupdatingCurrent, timeZone: .autoupdatingCurrent)
    }

    /// `bytes` as Finder writes a file's size, such as "12.4 MB".
    func size(_ bytes: UInt64) -> String {
        Int64(clamping: bytes).formatted(.byteCount(style: .file).locale(locale))
    }

    /// The time of day of `date`, such as "10:41".
    func time(_ date: Date) -> String {
        var style = Date.FormatStyle(date: .omitted, time: .shortened, locale: locale)
        style.timeZone = timeZone
        return date.formatted(style)
    }
}

/// Hands the Client's mount reports to the model, in the order the Client sends them.
private final class MountUpdates: MountListener {
    let continuation: AsyncStream<[MountReport]>.Continuation

    init(_ continuation: AsyncStream<[MountReport]>.Continuation) {
        self.continuation = continuation
    }

    func mountsChanged(mounts: [MountReport]) {
        continuation.yield(mounts)
    }
}

extension MountReport {
    /// Whether the mount is over.
    var isOver: Bool {
        switch state {
        case .unmounted, .failed, .removed: true
        case .mounting, .mounted, .unmounting: false
        }
    }

    /// Whether the Drive is mounted, so Finder can open it.
    var isMounted: Bool {
        switch state {
        case .mounted: true
        case .mounting, .unmounting, .unmounted, .failed, .removed: false
        }
    }
}

// MARK: - Drives and mounts

extension MenuModel {
    /// Mounts Drive `id` and remembers it for the next launch, or unmounts it and forgets
    /// it. A Drive that won't unmount stays toggled on.
    public func setMounted(_ id: String, _ on: Bool) async {
        guard let client, case .signedIn = signIn, !isUnmountingAll else { return }
        problem = nil
        if on {
            remember(id, on: true)
            await mount(id, with: client)
            return
        }
        remember(id, on: false)
        mountFailures[id] = nil
        do {
            try await client.unmount(driveId: id)
        } catch {
            remember(id, on: true)
            problem = .unmountFailed(drive: name(of: id), Self.detail(of: error))
        }
    }

    /// Opens Drive `id` in Finder, if it is mounted.
    public func openInFinder(_ id: String) {
        guard let report = mounts[id], report.isMounted else { return }
        openURL(URL(filePath: report.mountpoint, directoryHint: .isDirectory))
    }

    /// Whether the menu bar icon shows a badge: while anything is not yet uploaded.
    public var showsBadge: Bool {
        mounts.values.contains { $0.pending }
    }

    /// What VoiceOver says for the menu bar icon.
    public var iconDescription: String {
        showsBadge ? String(localized: "slashfs, uploading") : String(localized: "slashfs")
    }

    /// Starts hearing the Client's mount reports.
    func watchMounts(_ client: any SlashfsClient) {
        let (stream, continuation) = AsyncStream.makeStream(of: [MountReport].self)
        updates = Task { [weak self] in
            for await reports in stream {
                self?.apply(reports)
            }
        }
        do {
            try client.watchMounts(listener: MountUpdates(continuation))
        } catch {
            continuation.finish()
            problem = .mountsUnwatched(Self.detail(of: error))
        }
    }

    /// Lists the Drives, and mounts the ones toggled on that aren't yet. `quietly`, as every
    /// few minutes, the menu keeps the last list while it lists them, and if listing fails.
    func listDrives(quietly: Bool = false) async {
        guard let client else { return }
        if !quietly {
            drives = .listing
        }
        do {
            let list = try await client.drives()
            guard case .signedIn = signIn else { return }
            drives = .listed(list)
            forgetJoined(openedIn: list)
            await tellLostChanges(in: list, with: client)
            await refreshRecoveryKeyReminder(with: client)
            for drive in list.drives where toggledOn.contains(drive.id) {
                if let report = mounts[drive.id], !report.isOver { continue }
                await mount(drive.id, with: client)
            }
        } catch {
            guard case .signedIn = signIn, !quietly else { return }
            drives = .failed(Self.detail(of: error))
        }
    }

    /// Lists the Drives again without the menu showing it, as every few minutes: new
    /// invitations show, Workspaces the user joined open once an Admin's app let them in, and
    /// an Admin's app lets in the Members who joined.
    public func refresh() async {
        guard case .signedIn = signIn, onboarding == nil, !isUnmountingAll else { return }
        if case .listing = drives { return }
        await listDrives(quietly: true)
    }

    /// Starts listing the Drives again every `refreshInterval`, for as long as the model
    /// lives.
    func startRefreshing() {
        guard refreshing == nil else { return }
        let interval = refreshInterval
        refreshing = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: interval)
                guard let self else { return }
                await self.refresh()
            }
        }
    }

    private func mount(_ id: String, with client: any SlashfsClient) async {
        mountFailures[id] = nil
        do {
            try await client.mount(driveId: id)
        } catch {
            mountFailures[id] = Self.detail(of: error)
        }
    }

    func apply(_ reports: [MountReport]) {
        let earlier = mounts
        mounts = Dictionary(reports.map { ($0.driveId, $0) }, uniquingKeysWith: { _, last in last })
        showUploadWaitOnceUploading()
        let endedHere = unmountedHere.filter { mounts[$0]?.isOver ?? true }
        unmountedHere.subtract(endedHere)
        guard case .signedIn = signIn, !isUnmountingAll else { return }
        tellRemovals(in: reports, earlier: earlier)
        for report in reports where report.state == .unmounted && !endedHere.contains(report.driveId) {
            // The app didn't unmount it, so the user did, as with Eject in Finder.
            if let before = earlier[report.driveId], !before.isOver, toggledOn.contains(report.driveId) {
                remember(report.driveId, on: false)
            }
        }
        openMountedDrives()
        checkSetUpDrivesOpened()
        refreshRecoveryKeyReminderOnceMounted()
    }

    /// Tells the user, once per mount, about each Drive the Client unmounted because the
    /// account was removed from its Workspace, and stops mounting it. The Drives are listed
    /// again, so the Workspace's go from the menu.
    private func tellRemovals(in reports: [MountReport], earlier: [String: MountReport]) {
        var removed = false
        for report in reports where report.state == .removed && earlier[report.driveId]?.state != .removed {
            removed = true
            remember(report.driveId, on: false)
            notify(removalNotice(report.driveId, lost: earlier[report.driveId]))
        }
        if removed {
            Task { await listDrives() }
        }
    }

    private func removalNotice(_ id: String, lost before: MountReport?) -> Notice {
        let drive = name(of: id)
        let workspace: String
        if case .listed(let list) = drives,
            let workspaceId = list.drives.first(where: { $0.id == id })?.workspaceId,
            let info = list.workspaces.first(where: { $0.id == workspaceId })
        {
            workspace = name(of: info)
        } else {
            workspace = String(localized: "its Workspace")
        }
        let unmounted = String(localized: "\(drive) was unmounted from this Mac.")
        let body: String
        switch before {
        case .some(let report) where report.pendingBytes > 0:
            body = String(
                localized:
                    "\(unmounted) \(format.size(report.pendingBytes)) of changes to it weren’t uploaded, and are lost.")
        case .some(let report) where report.pending:
            body = String(localized: "\(unmounted) Changes to it that weren’t uploaded are lost.")
        default:
            body = unmounted
        }
        return Notice(
            id: "removed-\(id)", title: String(localized: "You were removed from \(workspace)"), body: body)
    }

    func remember(_ id: String, on: Bool) {
        if on {
            toggledOn.insert(id)
        } else {
            toggledOn.remove(id)
        }
        toggles?.driveIDs = toggledOn
    }

    func name(of id: String) -> String {
        guard case .listed(let list) = drives, let drive = list.drives.first(where: { $0.id == id })
        else { return String(localized: "the Drive") }
        return drive.name
    }
}

// MARK: - The menu's words for Drives

extension MenuModel {
    /// The top line: whether everything has reached 0G.
    var uploadEntries: [MenuEntry] {
        let reports = mounts.values
        if reports.contains(where: \.pending) {
            let bytes = reports.reduce(UInt64(0)) { $0 + $1.pendingBytes }
            return [
                .label(
                    bytes > 0
                        ? String(localized: "Uploading \(format.size(bytes))…")
                        : String(localized: "Uploading changes…"))
            ]
        } else if let last = reports.compactMap(\.lastCommitAt).max() {
            return [.label(String(localized: "All changes uploaded · \(format.time(last))"))]
        } else {
            return [.label(String(localized: "All changes uploaded"))]
        }
    }

    /// Each Drive with its state and its submenu, by name, or why there are none. Once the
    /// account belongs to a shared Workspace, the Drives are grouped under each Workspace's
    /// name, the personal one first.
    var driveEntries: [MenuEntry] {
        switch drives {
        case .notListed, .listing:
            return [.label(String(localized: "Loading your Drives…"))]
        case .failed(let detail):
            return [.label(String(localized: "slashfs couldn't list your Drives")), .label(Self.cut(detail))]
        case .listed(let list):
            let byName = list.drives
                .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
            var entries: [MenuEntry]
            if groupsByWorkspace {
                entries = []
                for (index, workspace) in list.workspaces.enumerated() {
                    if index > 0 { entries.append(.divider) }
                    entries.append(.label(name(of: workspace)))
                    let inIt = byName.filter { $0.workspaceId == workspace.id }
                    entries += inIt.isEmpty
                        ? [.label(String(localized: "No Drives yet"))] : inIt.map(driveEntry)
                }
            } else {
                entries = byName.map(driveEntry)
            }
            if list.unopened > 0 {
                entries.append(
                    .label(
                        list.unopened == 1
                            ? String(localized: "1 Drive needs your Recovery Key")
                            : String(localized: "\(list.unopened) Drives need your Recovery Key")))
            } else if entries.isEmpty {
                entries.append(.label(String(localized: "No Drives yet")))
            }
            return entries
        }
    }

    private func driveEntry(_ drive: DriveInfo) -> MenuEntry {
        let on = toggledOn.contains(drive.id)
        let report = mounts[drive.id]
        var entries: [MenuEntry] = []
        if let failure = failure(of: drive.id) {
            entries.append(.label(Self.cut(failure)))
        }
        entries.append(
            report?.isMounted == true
                ? .button(String(localized: "Open in Finder"), .openInFinder(drive.id))
                : .label(String(localized: "Open in Finder")))
        let canToggle = !isUnmountingAll && report?.state != .unmounting
        entries.append(
            .toggle(
                String(localized: "Mounted"), isOn: on,
                canToggle ? .setMounted(drive.id, !on) : nil))
        return .submenu(drive.name, subtitle: subtitle(on: on, report: report, id: drive.id), entries)
    }

    /// Why Drive `id` didn't mount, if it didn't.
    func failure(of id: String) -> String? {
        if let failure = mountFailures[id] { return failure }
        if case .failed(let detail) = mounts[id]?.state { return detail }
        return nil
    }

    /// The Drive's state, under its name.
    private func subtitle(on: Bool, report: MountReport?, id: String) -> String {
        if failure(of: id) != nil {
            return String(localized: "Couldn't mount")
        }
        guard let report, !(report.state == .unmounted) else {
            return on ? String(localized: "Mounting…") : String(localized: "Not mounted")
        }
        let left = report.pendingBytes > 0 ? format.size(report.pendingBytes) : nil
        switch report.state {
        case .mounting:
            return String(localized: "Mounting…")
        case .mounted where report.pending:
            return left.map { String(localized: "\($0) not yet uploaded") }
                ?? String(localized: "Changes not yet uploaded")
        case .mounted:
            return report.lastCommitAt.map { String(localized: "Last uploaded \(format.time($0))") }
                ?? String(localized: "Mounted")
        case .unmounting where report.pending:
            return left.map { String(localized: "Not mounted · Uploading \($0)…") }
                ?? String(localized: "Not mounted · Uploading changes…")
        case .unmounting, .unmounted, .failed, .removed:
            return String(localized: "Not mounted")
        }
    }
}
