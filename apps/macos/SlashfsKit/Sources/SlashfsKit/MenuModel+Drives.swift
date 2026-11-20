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
        case .unmounted, .failed: true
        case .mounting, .writable, .readOnly, .takingOver, .handingOver, .unmounting: false
        }
    }

    /// Whether the Drive is mounted, so Finder can open it.
    var isMounted: Bool {
        switch state {
        case .writable, .readOnly, .takingOver, .handingOver: true
        case .mounting, .unmounting, .unmounted, .failed: false
        }
    }

    /// Whether "Make writable here" can run: the Drive is read-only, with nothing left that
    /// a remount would lose.
    var canBeMadeWritable: Bool {
        if case .readOnly = state { !pending } else { false }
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
        takeOverFailures[id] = nil
        do {
            try await client.unmount(driveId: id)
        } catch {
            remember(id, on: true)
            problem = .unmountFailed(drive: name(of: id), Self.detail(of: error))
        }
    }

    /// Makes the read-only Drive `id` writable on this Mac, once the other Mac has uploaded
    /// what it had left. The menu says it waits meanwhile, with Cancel.
    public func makeWritable(_ id: String) async {
        guard let client, case .signedIn = signIn, !isUnmountingAll else { return }
        takeOverFailures[id] = nil
        do {
            try await client.takeOver(driveId: id)
        } catch {
            takeOverFailures[id] = Self.detail(of: error)
        }
    }

    /// Stops making Drive `id` writable while it waits for the other Mac. The Drive stays
    /// read-only.
    public func cancelMakingWritable(_ id: String) {
        guard let client else { return }
        // It only throws for an ID that is not a Drive ID, and the menu has only those.
        try? client.cancelTakeOver(driveId: id)
    }

    /// Opens Drive `id` in Finder, if it is mounted.
    public func openInFinder(_ id: String) {
        guard let report = mounts[id], report.isMounted else { return }
        openURL(URL(filePath: report.mountpoint, directoryHint: .isDirectory))
    }

    /// Unmounts every Drive and returns once each has uploaded what it had left, so the
    /// app can quit. The toggles stay, so the same Drives mount at the next launch.
    public func quit() async {
        isQuitting = true
        isUnmountingAll = true
        await client?.unmountAll()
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

    /// Lists the Drives, and mounts the ones toggled on that aren't yet.
    func listDrives() async {
        guard let client else { return }
        drives = .listing
        do {
            let list = try await client.drives()
            guard case .signedIn = signIn else { return }
            drives = .listed(list)
            for drive in list.drives where toggledOn.contains(drive.id) {
                if let report = mounts[drive.id], !report.isOver { continue }
                await mount(drive.id, with: client)
            }
        } catch {
            guard case .signedIn = signIn else { return }
            drives = .failed(Self.detail(of: error))
        }
    }

    private func mount(_ id: String, with client: any SlashfsClient) async {
        mountFailures[id] = nil
        takeOverFailures[id] = nil
        do {
            try await client.mount(driveId: id)
        } catch {
            mountFailures[id] = Self.detail(of: error)
        }
    }

    func apply(_ reports: [MountReport]) {
        let earlier = mounts
        mounts = Dictionary(reports.map { ($0.driveId, $0) }, uniquingKeysWith: { _, last in last })
        guard case .signedIn = signIn, !isUnmountingAll else { return }
        for report in reports where report.state == .unmounted {
            // The app didn't unmount it, so the user did, as with Eject in Finder.
            if let before = earlier[report.driveId], !before.isOver, toggledOn.contains(report.driveId) {
                remember(report.driveId, on: false)
            }
        }
        openMountedDrives()
        checkSetUpDrivesOpened()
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
        var entries: [MenuEntry]
        if reports.contains(where: \.pending) {
            let bytes = reports.reduce(UInt64(0)) { $0 + $1.pendingBytes }
            entries = [
                .label(
                    bytes > 0
                        ? String(localized: "Uploading \(format.size(bytes))…")
                        : String(localized: "Uploading changes…"))
            ]
        } else if let last = reports.compactMap(\.lastCommitAt).max() {
            entries = [.label(String(localized: "All changes uploaded · \(format.time(last))"))]
        } else {
            entries = [.label(String(localized: "All changes uploaded"))]
        }
        if isQuitting {
            entries.append(.label(String(localized: "Quitting once everything is uploaded…")))
        }
        return entries
    }

    /// Each Drive with its state and its submenu, by name, or why there are none.
    var driveEntries: [MenuEntry] {
        switch drives {
        case .notListed, .listing:
            return [.label(String(localized: "Loading your Drives…"))]
        case .failed(let detail):
            return [.label(String(localized: "slashfs couldn't list your Drives")), .label(Self.cut(detail))]
        case .listed(let list):
            var entries = list.drives
                .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
                .map(driveEntry)
            if list.unopened > 0 {
                entries.append(
                    .label(
                        list.unopened == 1
                            ? String(localized: "1 Drive needs your Recovery Phrase")
                            : String(localized: "\(list.unopened) Drives need your Recovery Phrase")))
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
        entries += takeOverEntries(report: report, id: drive.id)
        entries.append(
            report?.isMounted == true
                ? .button(String(localized: "Open in Finder"), .openInFinder(drive.id))
                : .label(String(localized: "Open in Finder")))
        entries += makeWritableEntries(report: report, id: drive.id)
        let canToggle = !isUnmountingAll && report?.state != .unmounting
        entries.append(
            .toggle(
                String(localized: "Mounted"), isOn: on,
                canToggle ? .setMounted(drive.id, !on) : nil))
        return .submenu(drive.name, subtitle: subtitle(on: on, report: report, id: drive.id), entries)
    }

    /// What the submenu says about who writes to the Drive, above its items.
    private func takeOverEntries(report: MountReport?, id: String) -> [MenuEntry] {
        guard let report else { return [] }
        var entries: [MenuEntry] = []
        if let failure = takeOverFailures[id] ?? report.takeOverFailure {
            entries += [.label(String(localized: "Couldn't make writable here")), .label(Self.cut(failure))]
        }
        switch report.state {
        case .readOnly(.leaseLost) where report.pending:
            entries.append(.label(String(localized: "Another Mac took over while this Mac was offline")))
        case .readOnly, .takingOver:
            if let asOf = report.headAsOf {
                entries.append(.label(String(localized: "Showing the Drive as of \(format.time(asOf))")))
            }
        case .mounting, .writable, .handingOver, .unmounting, .unmounted, .failed:
            break
        }
        return entries
    }

    /// "Make writable here" on a read-only Drive, or the wait for the other Mac with Cancel.
    private func makeWritableEntries(report: MountReport?, id: String) -> [MenuEntry] {
        guard let report, !isUnmountingAll else { return [] }
        if report.state == .takingOver {
            return [
                .label(String(localized: "Waiting for the other Mac to upload…")),
                .button(String(localized: "Cancel"), .cancelMakingWritable(id)),
            ]
        }
        return report.canBeMadeWritable
            ? [.button(String(localized: "Make writable here"), .makeWritable(id))] : []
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
        case .writable where report.pending:
            return left.map { String(localized: "Writable · \($0) not yet uploaded") }
                ?? String(localized: "Writable · Changes not yet uploaded")
        case .writable:
            return report.lastCommitAt.map { String(localized: "Writable · Last uploaded \(format.time($0))") }
                ?? String(localized: "Writable")
        case .readOnly(.leaseLost) where report.pending:
            return left.map { String(localized: "Read-only · \($0) can't be uploaded") }
                ?? String(localized: "Read-only · Changes can't be uploaded")
        case .readOnly:
            return String(localized: "Read-only: another Mac is writing")
        case .takingOver:
            return String(localized: "Waiting for the other Mac to upload…")
        case .handingOver:
            return left.map { String(localized: "Uploading \($0) before another Mac writes…") }
                ?? String(localized: "Uploading changes before another Mac writes…")
        case .unmounting where report.pending:
            return left.map { String(localized: "Not mounted · Uploading \($0)…") }
                ?? String(localized: "Not mounted · Uploading changes…")
        case .unmounting, .unmounted, .failed:
            return String(localized: "Not mounted")
        }
    }
}
