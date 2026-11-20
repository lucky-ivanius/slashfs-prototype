import Foundation

// MARK: - Setting up

extension MenuModel {
    /// How many words of the Recovery Phrase the user retypes before going on.
    static let retypedWords = 3

    /// Asks the app to show the setup window, as at a launch that needs setting up.
    public func showOnboarding() {
        onboardingWindowRequests += 1
    }

    /// Chooses "Create a Drive", for a first Mac.
    public func chooseCreate() {
        guard onboarding == .choose else { return }
        go(to: .nameDrive, saving: .naming)
    }

    /// Chooses "Enter Recovery Phrase", for another Mac.
    public func chooseRecover() {
        guard onboarding == .choose else { return }
        go(to: .enterPhrase, saving: .enteringPhrase)
    }

    /// Goes back a step, where there is one to go back to.
    public func goBack() {
        switch (onboarding, keptProgress?.progress) {
        case (.nameDrive, _), (.enterPhrase, _):
            go(to: .choose, saving: nil)
        case (.retype, .retyping(let id)?):
            go(to: .recoveryPhrase(phraseWords), saving: .showingPhrase(driveID: id))
        default:
            break
        }
    }

    /// Makes the first Drive, called `name`. The first Drive on the account also makes the
    /// Master Key, so its Recovery Phrase shows next.
    public func createFirstDrive(named name: String) async {
        guard let client, onboarding == .nameDrive, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        onboardingProblem = nil
        do {
            let made = try await client.createDrive(name: Self.trimmed(name))
            // The Drive exists now, so the progress is kept even if the step changed
            // meanwhile, as at Sign Out: the phrase must still show at the next sign-in.
            let next: OnboardingProgress
            if let phrase = made.recoveryPhrase {
                phraseWords = Self.words(of: phrase)
                next = .showingPhrase(driveID: made.drive.id)
            } else {
                next = .explainingPrompt(driveIDs: [made.drive.id])
            }
            keptProgress?.progress = next
            guard onboarding == .nameDrive else { return }
            onboarding = step(for: next)
        } catch {
            onboardingProblem = SetupProblem(error)
        }
    }

    /// Says the user has written the Recovery Phrase down, and asks for 3 of its words,
    /// picked at random.
    public func wroteDownPhrase() {
        guard case .recoveryPhrase = onboarding, case .showingPhrase(let id)? = keptProgress?.progress
        else { return }
        onboardingProblem = nil
        go(to: .retype(positions: Self.pickPositions(in: phraseWords.count)), saving: .retyping(driveID: id))
    }

    /// Checks the words the user retyped, in the order the retype step asks for them. Any
    /// that don't match keep the user on this step.
    public func confirmRetyped(_ typed: [String]) {
        guard case .retype(let positions) = onboarding, case .retyping(let id)? = keptProgress?.progress
        else { return }
        let wrong = positions.enumerated().compactMap { index, position -> Int? in
            let word = index < typed.count ? Self.normalised(typed[index]) : ""
            return word == phraseWords[position] ? nil : position + 1
        }
        guard wrong.isEmpty else {
            onboardingProblem = .wrongWords(wrong)
            return
        }
        onboardingProblem = nil
        phraseWords = []
        go(to: .networkPrompt, saving: .explainingPrompt(driveIDs: [id]))
    }

    /// Keeps the Master Key `phrase` spells on this Mac, if it opens the account's Drives, and
    /// lists them to pick from. A wrong phrase keeps nothing.
    public func recover(phrase: String) async {
        guard let client, onboarding == .enterPhrase, !onboardingIsBusy else { return }
        onboardingIsBusy = true
        defer { onboardingIsBusy = false }
        onboardingProblem = nil
        do {
            let list = try await client.recover(phrase: phrase)
            drives = .listed(list)
            keptProgress?.progress = .pickingDrives
            guard onboarding == .enterPhrase else { return }
            showPicker(list)
        } catch {
            onboardingProblem = SetupProblem(error)
        }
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

    /// Makes a Drive called `name` from "New Drive…". It starts toggled on, and opens in
    /// Finder once it is mounted. Returns whether it was made.
    public func createDrive(named name: String) async -> Bool {
        guard let client, case .signedIn = signIn, !isUnmountingAll, !isCreatingDrive else {
            return false
        }
        isCreatingDrive = true
        defer { isCreatingDrive = false }
        newDriveProblem = nil
        do {
            let made = try await client.createDrive(name: Self.trimmed(name))
            if let phrase = made.recoveryPhrase {
                // The account had no Drives, so this made its Master Key too. Its phrase
                // shows as it does at first launch, and setup mounts the Drive after.
                phraseWords = Self.words(of: phrase)
                go(to: .recoveryPhrase(phraseWords), saving: .showingPhrase(driveID: made.drive.id))
                showOnboarding()
            } else {
                remember(made.drive.id, on: true)
                opensWhenMounted.insert(made.drive.id)
            }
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
    /// listed. With no progress, a Mac that opens none of the account's Drives needs setting
    /// up, and one that opens some does not.
    func resumeOnboarding() async {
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
        onboardingProblem = nil
        if let ids = store.progress?.driveIDs {
            guard case .listed(let list) = drives else {
                // Whose setup this is can't be told until the Drives are listed.
                onboarding = .cantContinue
                if case .failed(let detail) = drives { onboardingProblem = .failed(detail) }
                return
            }
            if !Set(ids).isSubset(of: list.drives.map(\.id)) {
                // Another account left it, as when it signed out mid-setup: its Drives and its
                // phrase are not this account's.
                store.progress = nil
            }
        }
        switch store.progress {
        case nil, .naming?, .enteringPhrase?:
            let early = store.progress
            switch drives {
            case .listed(let list) where !list.drives.isEmpty:
                // Nothing was made yet, and this Mac opens Drives already.
                store.progress = nil
                onboarding = nil
            case .listed:
                onboarding = early.map(step(for:)) ?? .choose
            case .failed(let detail) where early != nil:
                onboarding = .cantContinue
                onboardingProblem = .failed(detail)
            case .failed, .notListed, .listing:
                // An offline Mac that isn't mid-setup is most likely set up already.
                onboarding = nil
            }
        case .showingPhrase?:
            await showPhraseAgain(retyping: false)
        case .retyping?:
            await showPhraseAgain(retyping: true)
        case .pickingDrives?:
            if case .listed(let list) = drives {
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

    /// Reads the Recovery Phrase from the Keychain again, to resume showing it or asking for
    /// some of its words.
    private func showPhraseAgain(retyping: Bool) async {
        guard let client else { return }
        do {
            guard let phrase = try await client.recoveryPhrase() else {
                go(to: .choose, saving: nil)
                onboardingProblem = .phraseUnavailable
                return
            }
            phraseWords = Self.words(of: phrase)
            onboarding =
                retyping
                ? .retype(positions: Self.pickPositions(in: phraseWords.count))
                : .recoveryPhrase(phraseWords)
        } catch {
            onboarding = .cantContinue
            onboardingProblem = SetupProblem(error)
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
        case .naming: .nameDrive
        case .enteringPhrase: .enterPhrase
        case .showingPhrase: .recoveryPhrase(phraseWords)
        case .retyping: .retype(positions: Self.pickPositions(in: phraseWords.count))
        case .pickingDrives: .cantContinue
        case .explainingPrompt: .networkPrompt
        case .opening: .opening
        }
    }

    static func words(of phrase: String) -> [String] {
        phrase.split(whereSeparator: \.isWhitespace).map { $0.lowercased() }
    }

    private static func normalised(_ word: String) -> String {
        word.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    private static func trimmed(_ name: String) -> String {
        name.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Whether `name` has anything to make a Drive with, once trimmed as making one trims
    /// it.
    public static func hasName(_ name: String) -> Bool {
        !trimmed(name).isEmpty
    }

    /// `retypedWords` distinct positions in a phrase of `count` words, in order.
    private static func pickPositions(in count: Int) -> [Int] {
        Array((0..<count).shuffled().prefix(retypedWords)).sorted()
    }
}
