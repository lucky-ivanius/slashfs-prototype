import Foundation

extension MenuModel {
    public func showOnboarding() {
        onboardingWindowRequests += 1
    }

    /// Makes the first Drive, which also makes the Master Key. An account another Mac set up
    /// meanwhile goes on to the Recovery Key instead
    public func createFirstDrive(named name: String) async {
        guard let client, onboarding == .nameDrive, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        onboardingProblem = nil
        do {
            let made = try await client.createDrive(name: Self.trimmed(name), workspaceId: nil)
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
            onboarding = .nameDrive
            onboardingProblem = .nothingToRecover
        } catch {
            onboardingProblem = SetupProblem(error)
        }
    }

    /// Lists the Drives again in case iCloud Keychain has brought the Master Key meanwhile
    public func checkForMasterKeyAgain() async {
        guard onboarding == .enterRecoveryKey, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        onboardingProblem = nil
        await listDrives()
        await resumeOnboarding(afterSignIn: true)
    }

    public func setPicked(_ id: String, _ on: Bool) {
        guard case .pickDrives = onboarding else { return }
        if on {
            pickedDrives.insert(id)
        } else {
            pickedDrives.remove(id)
        }
    }

    public func confirmPicked() {
        guard case .pickDrives = onboarding, !pickedDrives.isEmpty else { return }
        go(to: .networkPrompt, saving: .explainingPrompt(driveIDs: pickedDrives.sorted()))
    }

    /// Mounts the Drives setup made or picked and opens each in Finder once mounted. Also
    /// retries after a mount failed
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

    public func retryOnboarding() async {
        guard onboarding == .cantContinue, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        await listDrives()
        await resumeOnboarding()
    }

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

    public func clearNewDriveProblem() {
        newDriveProblem = nil
    }

    /// Puts setup at the step its kept progress says or, with none, at the step the listed
    /// Drives imply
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
                onboarding = .cantContinue
                if case .failed(let detail) = drives { onboardingProblem = .failed(detail) }
                return
            }
            if !Set(ids).isSubset(of: list.drives.map(\.id)) {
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

    private func openSetUpDrives(_ ids: [String]) async {
        onboardingProblem = nil
        for id in ids {
            remember(id, on: true)
            mountFailures[id] = nil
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

    private var setUpDriveIDs: [String] {
        guard onboarding == .opening, case .opening(let ids)? = keptProgress?.progress else { return [] }
        return ids
    }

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

    public static func hasName(_ name: String) -> Bool {
        !trimmed(name).isEmpty
    }
}
