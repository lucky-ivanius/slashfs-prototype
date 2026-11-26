import Foundation

// MARK: - Setting up

extension MenuModel {
    /// Asks the app to show the setup window, as at a launch that needs setting up.
    public func showOnboarding() {
        onboardingWindowRequests += 1
    }

    /// Makes the first Drive, called `name`, which also makes the Master Key. Nothing about
    /// the key shows: the network-volume prompt comes next. An account that turns out to be
    /// set up already, as by another Mac meanwhile, goes on to the Recovery Key instead.
    public func createFirstDrive(named name: String) async {
        guard let client, onboarding == .nameDrive, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        onboardingProblem = nil
        do {
            let made = try await client.createDrive(name: Self.trimmed(name), workspaceId: nil)
            // The Drive exists now, so the progress is kept even if the step changed
            // meanwhile, as at Sign Out: it mounts at the next sign-in.
            let next = OnboardingProgress.explainingPrompt(driveIDs: [made.id])
            keptProgress?.progress = next
            guard onboarding == .nameDrive else { return }
            onboarding = step(for: next)
        } catch ClientError.NeedsRecoveryKey {
            onboarding = .enterRecoveryKey
            onboardingProblem = .needsRecoveryKey
        } catch {
            onboardingProblem = SetupProblem(error)
        }
    }

    /// Keeps the Master Key that `recoveryKey` spells, as the 24 words or the code, on this
    /// Mac, if it opens the account, and lists the Drives to pick from. A wrong Recovery Key
    /// keeps nothing.
    public func recover(recoveryKey: String) async {
        guard let client, onboarding == .enterRecoveryKey, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        onboardingProblem = nil
        do {
            let list = try await client.recover(recoveryKey: recoveryKey)
            drives = .listed(list)
            keptProgress?.progress = .pickingDrives
            guard onboarding == .enterRecoveryKey else { return }
            showPicker(list)
        } catch ClientError.NothingToRecover {
            // Nothing is set up yet after all, so this is the account's first Mac.
            onboarding = .nameDrive
            onboardingProblem = .nothingToRecover
        } catch {
            onboardingProblem = SetupProblem(error)
        }
    }

    /// Lists the Drives again while setup asks for the Recovery Key, in case iCloud Keychain
    /// has brought the Master Key meanwhile. If it has, the Drives show to pick from.
    public func checkForMasterKeyAgain() async {
        guard onboarding == .enterRecoveryKey, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        onboardingProblem = nil
        await listDrives()
        await resumeOnboarding(afterSignIn: true)
    }

    /// Picks Drive `id` to mount at the end of setup, or leaves it out.
    public func setPicked(_ id: String, _ on: Bool) {
        guard case .pickDrives = onboarding else { return }
        if on {
            pickedDrives.insert(id)
        } else {
            pickedDrives.remove(id)
        }
    }

    /// Goes on with the picked Drives. At least one must be picked.
    public func confirmPicked() {
        guard case .pickDrives = onboarding, !pickedDrives.isEmpty else { return }
        go(to: .networkPrompt, saving: .explainingPrompt(driveIDs: pickedDrives.sorted()))
    }

    /// Mounts the Drives setup made or picked, toggled on for later launches, and opens
    /// each in Finder once it is mounted. Setup is over once they all are. It also tries
    /// again after a mount failed.
    public func continuePastNetworkPrompt() async {
        let ids: [String]
        switch (onboarding, keptProgress?.progress) {
        case (.networkPrompt, .explainingPrompt(let driveIDs)?), (.opening, .opening(let driveIDs)?):
            ids = driveIDs
        default:
            return
        }
        go(to: .opening, saving: .opening(driveIDs: ids))
        await openSetUpDrives(ids)
    }

    /// Tries the step that couldn't go on again.
    public func retryOnboarding() async {
        guard onboarding == .cantContinue, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        await listDrives()
        await resumeOnboarding()
    }

    /// Makes a Drive called `name` from "New Drive…", in the Workspace `workspaceId`, or the
    /// personal one. It starts toggled on, and opens in Finder once it is mounted. Returns
    /// whether it was made.
    public func createDrive(named name: String, in workspaceId: String? = nil) async -> Bool {
        guard let client, case .signedIn = signIn, !isUnmountingAll, !isCreatingDrive else {
            return false
        }
        isCreatingDrive = true
        defer { isCreatingDrive = false }
        newDriveProblem = nil
        do {
            let made = try await client.createDrive(
                name: Self.trimmed(name), workspaceId: sharedID(workspaceId))
            remember(made.id, on: true)
            opensWhenMounted.insert(made.id)
            await listDrives()
            return true
        } catch {
            newDriveProblem = SetupProblem(error)
            return false
        }
    }

    /// Forgets why the last "New Drive…" failed, as when its window opens again.
    public func clearNewDriveProblem() {
        newDriveProblem = nil
    }

    // MARK: Resuming

    /// Puts setup at the step its kept progress says, once sign-in is known and the Drives
    /// listed. With no progress, the Drives say where it stands: an account with none names
    /// its first one, and a Mac that opens none of an account's Drives asks for the Recovery
    /// Key. A Mac that opens them is set up, except right after a sign-in on a Mac that
    /// mounts none of them, as on a Mac that iCloud Keychain gave the Master Key: it picks
    /// Drives to mount.
    func resumeOnboarding(afterSignIn: Bool = false) async {
        guard client != nil, let store = keptProgress else {
            onboarding = nil
            return
        }
        switch signIn {
        case .signedIn:
            break
        case .signedOut, .waitingForBrowser:
            onboarding = .signIn
            return
        case .checking, .unavailable:
            onboarding = nil
            return
        }
        if let ids = store.progress?.driveIDs {
            guard case .listed(let list) = drives else {
                // Whose setup this is can't be told until the Drives are listed.
                onboarding = .cantContinue
                if case .failed(let detail) = drives { onboardingProblem = .failed(detail) }
                return
            }
            if !Set(ids).isSubset(of: list.drives.map(\.id)) {
                // Another account left it, as when it signed out mid-setup: its Drives are not
                // this account's.
                store.progress = nil
            }
        }
        switch store.progress {
        case nil:
            switch drives {
            case .listed(let list) where !list.drives.isEmpty:
                let mountsSome = list.drives.contains { toggledOn.contains($0.id) }
                if afterSignIn, !mountsSome {
                    store.progress = .pickingDrives
                    showPicker(list)
                } else {
                    onboarding = nil
                }
            case .listed(let list) where list.unopened > 0:
                onboarding = .enterRecoveryKey
            case .listed:
                onboarding = .nameDrive
            case .failed, .notListed, .listing:
                // An offline Mac that isn't mid-setup is most likely set up already.
                onboarding = nil
            }
        case .pickingDrives?:
            if case .listed(let list) = drives, !list.drives.isEmpty {
                showPicker(list)
            } else {
                onboarding = .cantContinue
                if case .failed(let detail) = drives { onboardingProblem = .failed(detail) }
            }
        case .explainingPrompt?:
            onboarding = .networkPrompt
        case .opening(let ids)?:
            onboarding = .opening
            await openSetUpDrives(ids)
        }
    }

    private func showPicker(_ list: DriveList) {
        let sorted = list.drives.sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
        pickedDrives = Set(sorted.map(\.id))
        onboarding = .pickDrives(sorted)
    }

    // MARK: Mounting at the end

    private func openSetUpDrives(_ ids: [String]) async {
        onboardingProblem = nil
        for id in ids {
            remember(id, on: true)
            mountFailures[id] = nil
            // A mount that is over is from before; only a new one's reports count.
            if mounts[id]?.isOver == true { mounts[id] = nil }
        }
        opensWhenMounted.formUnion(ids)
        openMountedDrives()
        await listDrives()
        if case .failed(let detail) = drives {
            onboardingProblem = .failed(detail)
            return
        }
        checkSetUpDrivesOpened()
    }

    /// The Drives setup is mounting, by Drive ID.
    private var setUpDriveIDs: [String] {
        guard onboarding == .opening, case .opening(let ids)? = keptProgress?.progress else { return [] }
        return ids
    }

    /// Opens in Finder each Drive waiting to, once it is mounted. It stops waiting for one
    /// whose mount failed, except while setup mounts it: a report of an earlier mount may
    /// still say failed, so setup waits until the user tries again or a new mount lands.
    func openMountedDrives() {
        let setUp = Set(setUpDriveIDs)
        for id in opensWhenMounted.sorted() {
            guard let report = mounts[id] else { continue }
            if report.isMounted {
                opensWhenMounted.remove(id)
                openInFinder(id)
            } else if case .failed = report.state, !setUp.contains(id) {
                opensWhenMounted.remove(id)
            }
        }
    }

    /// Ends setup once every Drive it mounts is open in Finder, and meanwhile says if one
    /// failed to mount.
    func checkSetUpDrivesOpened() {
        let ids = setUpDriveIDs
        guard !ids.isEmpty else { return }
        let waiting = ids.filter(opensWhenMounted.contains)
        guard !waiting.isEmpty else {
            onboardingProblem = nil
            keptProgress?.progress = nil
            onboarding = nil
            return
        }
        if let id = waiting.first(where: { failure(of: $0) != nil }), let detail = failure(of: id) {
            onboardingProblem = .mountFailed(drive: name(of: id), detail)
        }
    }

    // MARK: Helpers

    private func go(to step: OnboardingStep, saving kept: OnboardingProgress?) {
        keptProgress?.progress = kept
        onboarding = step
    }

    private func step(for kept: OnboardingProgress) -> OnboardingStep {
        switch kept {
        case .pickingDrives: .cantContinue
        case .explainingPrompt: .networkPrompt
        case .opening: .opening
        }
    }

    static func trimmed(_ name: String) -> String {
        name.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Whether `name` has anything to make a Drive with, once trimmed as making one trims
    /// it.
    public static func hasName(_ name: String) -> Bool {
        !trimmed(name).isEmpty
    }
}
