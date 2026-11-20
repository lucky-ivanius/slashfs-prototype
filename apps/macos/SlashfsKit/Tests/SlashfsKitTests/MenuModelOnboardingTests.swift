import Foundation
import SlashfsKit
import Testing

/// Setting slashfs up at first launch, on a first Mac and on another Mac, and "New Drive…"
/// (SPEC §5.8).
@MainActor
struct MenuModelOnboardingTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let toggles = MemoryToggles()
    let progress = MemoryOnboarding()
    let opened = OpenedPages()

    static let work = DriveInfo(id: "work", name: "Work")
    static let photos = DriveInfo(id: "photos", name: "Photos")
    static let words = FakeClient.phrase.split(separator: " ").map(String.init)

    func model(client: FakeClient? = nil) -> MenuModel {
        MenuModel(
            client: client ?? self.client, toggles: toggles, progress: progress,
            openURL: opened.open)
    }

    func started(client: FakeClient? = nil) async -> MenuModel {
        let model = model(client: client)
        await model.start()
        return model
    }

    /// The words the retype step asks for, as the user reads them off their paper.
    func asked(_ model: MenuModel) throws -> [String] {
        guard case .retype(let positions) = model.onboarding else {
            Issue.record("not at the retype step: \(String(describing: model.onboarding))")
            return []
        }
        return positions.map { Self.words[$0] }
    }

    /// Creates the first Drive and retypes the words it asks for.
    func createdAndConfirmed(_ model: MenuModel, name: String = "Work") async throws {
        model.chooseCreate()
        await model.createFirstDrive(named: name)
        model.wroteDownPhrase()
        model.confirmRetyped(try asked(model))
    }

    func mountpoint(_ id: String) -> URL {
        URL(filePath: "/Users/ada/slashfs/\(id)", directoryHint: .isDirectory)
    }

    // MARK: Where it starts

    @Test func aMacNobodyIsSignedInToStartsAtSignInAndAsksForTheWindow() async {
        let model = await started(client: FakeClient())

        #expect(model.onboarding == .signIn)
        #expect(model.onboardingWindowRequests == 1)
    }

    @Test func signingInOnANewAccountGoesOnToTheChoice() async throws {
        let client = FakeClient()
        let model = await started(client: client)

        let signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isWaitingForBrowser }
        client.browserComesBack(with: .success(Account(name: "Ada Lovelace")))
        await signingIn.value

        #expect(model.onboarding == .choose)
    }

    @Test func aMacWhoseMasterKeyOpensTheAccountsDrivesIsSetUp() async {
        client.have([Self.work])

        let model = await started()

        #expect(model.onboarding == nil)
        #expect(model.onboardingWindowRequests == 0)
    }

    @Test func aSignedInMacThatOpensNoDrivesOffersTheChoiceAndContinueSetupInTheMenu() async {
        client.accountHas([Self.work])

        let model = await started()

        #expect(model.onboarding == .choose)
        #expect(model.onboardingWindowRequests == 1)
        #expect(model.menu.contains(.button("Continue Setup…", .showOnboarding)))
        #expect(!model.menu.contains(.button("New Drive…", .newDrive)))
    }

    // MARK: A first Mac

    @Test func creatingTheFirstDriveShowsItsRecoveryPhraseThenAsksForThreeOfItsWords() async {
        let model = await started()

        model.chooseCreate()
        #expect(model.onboarding == .nameDrive)
        await model.createFirstDrive(named: "Work")
        #expect(model.onboarding == .recoveryPhrase(Self.words))
        #expect(client.created == ["Work"])

        model.wroteDownPhrase()
        guard case .retype(let positions) = model.onboarding else {
            Issue.record("not at the retype step")
            return
        }
        #expect(positions.count == 3)
        #expect(Set(positions).count == 3)
        #expect(positions.allSatisfy { (0..<24).contains($0) })
        #expect(positions == positions.sorted())
    }

    @Test func aWrongRetypedWordStopsTheUserGoingOn() async throws {
        let model = await started()
        model.chooseCreate()
        await model.createFirstDrive(named: "Work")
        model.wroteDownPhrase()
        let step = model.onboarding
        var typed = try asked(model)
        typed[1] = typed[1] == "zoo" ? "zebra" : "zoo"

        model.confirmRetyped(typed)

        #expect(model.onboarding == step)
        guard case .retype(let positions) = step else { return }
        #expect(model.onboardingProblem == .wrongWords([positions[1] + 1]))
    }

    @Test func retypedWordsMatchWhateverTheirCaseAndSpacing() async throws {
        let model = await started()
        model.chooseCreate()
        await model.createFirstDrive(named: "Work")
        model.wroteDownPhrase()

        model.confirmRetyped(try asked(model).map { "  \($0.uppercased()) " })

        #expect(model.onboarding == .networkPrompt)
        #expect(model.onboardingProblem == nil)
    }

    @Test func goingBackFromTheRetypeStepShowsThePhraseAgain() async {
        let model = await started()
        model.chooseCreate()
        await model.createFirstDrive(named: "Work")
        model.wroteDownPhrase()

        model.goBack()

        #expect(model.onboarding == .recoveryPhrase(Self.words))
    }

    @Test func theRightWordsGoOnToTheNetworkVolumePromptThenMountTheDriveAndOpenItInFinder()
        async throws
    {
        let model = await started()
        try await createdAndConfirmed(model)
        #expect(model.onboarding == .networkPrompt)

        await model.continuePastNetworkPrompt()
        #expect(model.onboarding == .opening)
        #expect(client.mounts == ["work"])
        #expect(model.toggledOn == ["work"])
        #expect(opened.urls.isEmpty)

        client.report("work", .writable)
        try await waitUntil { model.onboarding == nil }

        #expect(opened.urls == [mountpoint("work")])
        #expect(progress.progress == nil)
    }

    @Test func aMountThatFailsAtTheEndSaysSoAndCanBeTriedAgain() async throws {
        let model = await started()
        try await createdAndConfirmed(model)
        client.failMounting("work", with: .Failed(detail: "0G is down"))

        await model.continuePastNetworkPrompt()

        #expect(model.onboarding == .opening)
        #expect(model.onboardingProblem == .mountFailed(drive: "Work", "0G is down"))
        client.failMounting("work", with: .Failed(detail: "still down"))
        await model.continuePastNetworkPrompt()
        #expect(model.onboardingProblem == .mountFailed(drive: "Work", "still down"))
    }

    @Test(arguments: [
        (ClientError.DriveNameInvalid(problem: .slash), SetupProblem.nameInvalid(.slash)),
        (ClientError.DriveNameTaken, SetupProblem.nameTaken),
        (ClientError.NeedsRecoveryPhrase, SetupProblem.needsRecoveryPhrase),
        (ClientError.Failed(detail: "offline"), SetupProblem.failed("offline")),
    ])
    func aDriveThatCantBeMadeSaysWhyAndStaysOnTheName(error: ClientError, problem: SetupProblem)
        async
    {
        let model = await started()
        model.chooseCreate()
        client.failCreatingDrives(with: error)

        await model.createFirstDrive(named: "a/b")

        #expect(model.onboarding == .nameDrive)
        #expect(model.onboardingProblem == problem)
    }

    // MARK: Another Mac

    @Test func theRightPhraseListsTheAccountsDrivesToPickThenMountsThePickedOnes() async throws {
        client.accountHas([Self.work, Self.photos])
        let model = await started()

        model.chooseRecover()
        #expect(model.onboarding == .enterPhrase)
        await model.recover(phrase: FakeClient.phrase)
        #expect(model.onboarding == .pickDrives([Self.photos, Self.work]))
        #expect(model.pickedDrives == ["photos", "work"])
        #expect(client.keptPhrase == FakeClient.phrase)

        model.setPicked("photos", false)
        model.confirmPicked()
        #expect(model.onboarding == .networkPrompt)
        await model.continuePastNetworkPrompt()
        client.report("work", .writable)
        try await waitUntil { model.onboarding == nil }

        #expect(client.mounts == ["work"])
        #expect(opened.urls == [mountpoint("work")])
    }

    @Test func aWrongPhraseStoresNothingAndSaysSo() async {
        client.accountHas([Self.work])
        let model = await started()
        model.chooseRecover()
        let someoneElses = Array(repeating: "zoo", count: 24).joined(separator: " ")

        await model.recover(phrase: someoneElses)

        #expect(model.onboarding == .enterPhrase)
        #expect(model.onboardingProblem == .phraseOpensNoDrives)
        #expect(client.keptPhrase == nil)
    }

    @Test func aPhraseThatIsntOneSaysWhatIsWrong() async {
        client.accountHas([Self.work])
        let model = await started()
        model.chooseRecover()

        await model.recover(phrase: "abandon ability")

        #expect(model.onboarding == .enterPhrase)
        #expect(
            model.onboardingProblem
                == .phraseInvalid("it has 2 words, but a Recovery Phrase has 24"))
    }

    @Test func noDriveCanBePickedOffCompletely() async {
        client.accountHas([Self.work])
        let model = await started()
        model.chooseRecover()
        await model.recover(phrase: FakeClient.phrase)

        model.setPicked("work", false)
        model.confirmPicked()

        #expect(model.onboarding == .pickDrives([Self.work]))
    }

    // MARK: Resuming

    @Test func quittingAtThePhraseAndRelaunchingShowsThePhraseAgainWithoutSigningIn() async {
        let model = await started()
        model.chooseCreate()
        await model.createFirstDrive(named: "Work")

        let relaunched = await started()

        #expect(relaunched.signIn == .signedIn(Account(name: "Ada Lovelace")))
        #expect(relaunched.onboarding == .recoveryPhrase(Self.words))
        #expect(client.created == ["Work"])
    }

    @Test func quittingAtTheRetypeStepResumesThere() async throws {
        let model = await started()
        model.chooseCreate()
        await model.createFirstDrive(named: "Work")
        model.wroteDownPhrase()

        let relaunched = await started()

        guard case .retype = relaunched.onboarding else {
            Issue.record("resumed at \(String(describing: relaunched.onboarding))")
            return
        }
        relaunched.confirmRetyped(try asked(relaunched))
        #expect(relaunched.onboarding == .networkPrompt)
    }

    @Test(arguments: [
        { (model: MenuModel) async in model.chooseCreate() },
        { (model: MenuModel) async in model.chooseRecover() },
        { (model: MenuModel) async in
            model.chooseRecover()
            await model.recover(phrase: FakeClient.phrase)
        },
        { (model: MenuModel) async in
            model.chooseRecover()
            await model.recover(phrase: FakeClient.phrase)
            model.confirmPicked()
        },
    ] as [@MainActor @Sendable (MenuModel) async -> Void])
    func quittingMidOnboardingResumesAtTheSameStep(steps: @MainActor @Sendable (MenuModel) async -> Void)
        async
    {
        client.accountHas([Self.work])
        let model = await started()
        await steps(model)
        let step = model.onboarding

        let relaunched = await started()

        #expect(relaunched.onboarding == step)
    }

    @Test func quittingWhileTheDrivesMountResumesMountingThem() async throws {
        let model = await started()
        try await createdAndConfirmed(model)
        // Quit while the Drive is still mounting.
        await model.continuePastNetworkPrompt()

        let relaunched = await started()
        #expect(relaunched.onboarding == .opening)
        client.report("work", .writable)
        try await waitUntil { relaunched.onboarding == nil }

        #expect(opened.urls.contains(mountpoint("work")))
    }

    @Test func progressLeftByAnotherAccountIsDroppedWithoutReadingAPhrase() async {
        let model = await started()
        model.chooseCreate()
        await model.createFirstDrive(named: "Work")
        // Signs out mid-setup, and an account that is set up on this Mac signs in.
        let other = FakeClient(account: Account(name: "Grace Hopper"))
        other.have([Self.photos])

        let relaunched = await started(client: other)

        #expect(relaunched.onboarding == nil)
        #expect(progress.progress == nil)
        #expect(other.phraseReads == 0)
        #expect(other.mounts.isEmpty)
    }

    @Test func drivesOfAnotherAccountLeftToMountAreNotMounted() async throws {
        let model = await started()
        try await createdAndConfirmed(model)
        let other = FakeClient(account: Account(name: "Grace Hopper"))
        other.have([Self.photos])

        let relaunched = await started(client: other)

        #expect(relaunched.onboarding == nil)
        #expect(other.mounts.isEmpty)
        #expect(!relaunched.toggledOn.contains("work"))
    }

    @Test func thePhraseIsNeverReadOnceOnboardingIsOver() async throws {
        let model = await started()
        try await createdAndConfirmed(model)
        await model.continuePastNetworkPrompt()
        client.report("work", .writable)
        try await waitUntil { model.onboarding == nil }
        let reads = client.phraseReads

        let relaunched = await started()

        #expect(relaunched.onboarding == nil)
        #expect(client.phraseReads == reads)
    }

    // MARK: New Drive…

    @Test func aSetUpMacOffersNewDriveUnderItsDrives() async {
        client.have([Self.work])

        let model = await started()

        #expect(
            model.menu.suffix(5) == [
                .submenu(
                    "Work", subtitle: "Not mounted",
                    [
                        .label("Open in Finder"),
                        .toggle("Mounted", isOn: false, .setMounted("work", true)),
                    ]),
                .button("New Drive…", .newDrive),
                .divider,
                .label("Ada Lovelace"),
                .button("Sign Out", .signOut),
            ])
    }

    @Test func newDriveMakesADriveThatStartsToggledOnAndOpensInFinder() async throws {
        client.have([Self.work])
        let model = await started()

        let made = await model.createDrive(named: "Photos")

        #expect(made)
        #expect(client.created == ["Photos"])
        #expect(model.toggledOn == ["photos"])
        #expect(client.mounts == ["photos"])
        #expect(submenuNames(model).contains("Photos"))
        client.report("photos", .writable)
        try await waitUntil { !opened.urls.isEmpty }
        #expect(opened.urls == [mountpoint("photos")])
        #expect(model.onboarding == nil)
    }

    @Test func aNewDriveThatCantBeMadeSaysWhy() async {
        client.have([Self.work])
        let model = await started()

        let made = await model.createDrive(named: "Work")

        #expect(!made)
        #expect(model.newDriveProblem == .nameTaken)
        #expect(model.toggledOn.isEmpty)
    }

    func submenuNames(_ model: MenuModel) -> [String] {
        model.menu.compactMap {
            if case .submenu(let name, _, _) = $0 { name } else { nil }
        }
    }
}
