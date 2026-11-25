import Foundation
import SlashfsKit
import Testing

/// Setting slashfs up at first launch, with no phrase to see (SPEC §5.8, ADR-0019): a new
/// account, a Mac that iCloud Keychain gave the Master Key, a Mac that needs the Recovery
/// Key, and "New Drive…".
@MainActor
struct MenuModelOnboardingTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let toggles = MemoryToggles()
    let progress = MemoryOnboarding()
    let opened = OpenedPages()

    static let work = DriveInfo(id: "work", name: "Work")
    static let photos = DriveInfo(id: "photos", name: "Photos")
    nonisolated static let words = FakeClient.key.words.joined(separator: " ")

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

    /// Signs in on `client`, with the browser coming back for Ada.
    func signedIn(_ model: MenuModel, on client: FakeClient) async throws {
        let signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isWaitingForBrowser }
        client.browserComesBack(with: .success(Account(name: "Ada Lovelace")))
        await signingIn.value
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

    @Test func signingInOnANewAccountGoesStraightOnToNamingTheFirstDrive() async throws {
        let client = FakeClient()
        let model = await started(client: client)

        try await signedIn(model, on: client)

        #expect(model.onboarding == .nameDrive)
    }

    @Test func aMacThatMountsTheAccountsDrivesIsSetUp() async {
        client.have([Self.work])
        toggles.driveIDs = ["work"]

        let model = await started()

        #expect(model.onboarding == nil)
        #expect(model.onboardingWindowRequests == 0)
    }

    @Test func aMacWithoutTheMasterKeyAsksForTheRecoveryKeyAndOffersContinueSetup() async {
        client.accountHas([Self.work])

        let model = await started()

        #expect(model.onboarding == .enterRecoveryKey)
        #expect(model.onboardingWindowRequests == 1)
        #expect(model.menu.contains(.button("Continue Setup…", .showOnboarding)))
        #expect(!model.menu.contains(.button("New Drive…", .newDrive)))
    }

    // MARK: A new account

    @Test func aNewUserNamesTheirDriveAndReachesItInFinderWithoutSeeingAKey() async throws {
        let client = FakeClient()
        let model = await started(client: client)
        try await signedIn(model, on: client)
        var steps = [model.onboarding]

        await model.createFirstDrive(named: "Work")
        steps.append(model.onboarding)
        await model.continuePastNetworkPrompt()
        steps.append(model.onboarding)
        client.report("work", .mounted)
        try await waitUntil { model.onboarding == nil }

        #expect(steps == [.nameDrive, .networkPrompt, .opening])
        #expect(client.created == ["Work"])
        #expect(client.keyReads == 0)
        #expect(model.recoveryKey == nil)
        #expect(client.mounts == ["work"])
        #expect(model.toggledOn == ["work"])
        #expect(opened.urls.filter(\.isFileURL) == [mountpoint("work")])
        #expect(progress.progress == nil)
    }

    @Test func aMountThatFailsAtTheEndSaysSoAndCanBeTriedAgain() async throws {
        let model = await started()
        await model.createFirstDrive(named: "Work")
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
        (ClientError.Failed(detail: "offline"), SetupProblem.failed("offline")),
    ])
    func aDriveThatCantBeMadeSaysWhyAndStaysOnTheName(error: ClientError, problem: SetupProblem)
        async
    {
        let model = await started()
        client.failCreatingDrives(with: error)

        await model.createFirstDrive(named: "a/b")

        #expect(model.onboarding == .nameDrive)
        #expect(model.onboardingProblem == problem)
    }

    @Test func anAccountSetUpElsewhereMeanwhileGoesOnToTheRecoveryKey() async {
        let model = await started()
        client.failCreatingDrives(with: .NeedsRecoveryKey)

        await model.createFirstDrive(named: "Work")

        #expect(model.onboarding == .enterRecoveryKey)
        #expect(model.onboardingProblem == .needsRecoveryKey)
    }

    // MARK: A Mac that iCloud Keychain gave the Master Key

    @Test func signingInOnAMacThatHasTheMasterKeySkipsNamingAndPicksDrivesToMount() async throws {
        let client = FakeClient()
        let model = await started(client: client)
        client.have([Self.work, Self.photos])

        try await signedIn(model, on: client)

        #expect(model.onboarding == .pickDrives([Self.photos, Self.work]))
        #expect(model.pickedDrives == ["photos", "work"])
        #expect(client.created.isEmpty)
        model.setPicked("photos", false)
        model.confirmPicked()
        #expect(model.onboarding == .networkPrompt)
        await model.continuePastNetworkPrompt()
        client.report("work", .mounted)
        try await waitUntil { model.onboarding == nil }
        #expect(client.mounts == ["work"])
        #expect(opened.urls.filter(\.isFileURL) == [mountpoint("work")])
    }

    @Test func signingBackInOnAMacThatMountsItsDrivesNeedsNoSetup() async throws {
        let client = FakeClient()
        toggles.driveIDs = ["work"]
        let model = await started(client: client)
        client.have([Self.work])

        try await signedIn(model, on: client)

        #expect(model.onboarding == nil)
    }

    // MARK: A Mac without the Master Key

    @Test(arguments: [MenuModelOnboardingTests.words, FakeClient.key.code])
    func theRecoveryKeyAsWordsOrAsTheCodeListsTheDrivesToPickThenMountsThem(recoveryKey: String)
        async throws
    {
        client.accountHas([Self.work, Self.photos])
        let model = await started()

        await model.recover(recoveryKey: recoveryKey)

        #expect(model.onboarding == .pickDrives([Self.photos, Self.work]))
        #expect(client.keptKey == FakeClient.key)
        model.confirmPicked()
        await model.continuePastNetworkPrompt()
        client.report("photos", .mounted)
        client.report("work", .mounted)
        try await waitUntil { model.onboarding == nil }
        #expect(client.mounts.sorted() == ["photos", "work"])
    }

    @Test(arguments: [
        (ClientError.WrongRecoveryKey, SetupProblem.wrongRecoveryKey),
        (
            ClientError.RecoveryKeyInvalid(problem: .unknownWord(position: 5)),
            SetupProblem.recoveryKeyInvalid(.unknownWord(position: 5))
        ),
        (
            ClientError.RecoveryKeyInvalid(problem: .codeChecksum),
            SetupProblem.recoveryKeyInvalid(.codeChecksum)
        ),
    ])
    func aRecoveryKeyTheClientRefusesStoresNothingAndSaysWhy(error: ClientError, problem: SetupProblem)
        async
    {
        client.accountHas([Self.work])
        client.failRecovering(with: error)
        let model = await started()

        await model.recover(recoveryKey: Self.words)

        #expect(model.onboarding == .enterRecoveryKey)
        #expect(model.onboardingProblem == problem)
        #expect(client.keptKey == nil)
    }

    @Test func anotherAccountsRecoveryKeyIsRefused() async {
        client.accountHas([Self.work])
        let model = await started()

        await model.recover(recoveryKey: FakeClient.someoneElses.code)

        #expect(model.onboarding == .enterRecoveryKey)
        #expect(model.onboardingProblem == .wrongRecoveryKey)
        #expect(client.keptKey == nil)
    }

    @Test func eachRecoveryKeyProblemSaysNothingWasStored() {
        let problems: [RecoveryKeyProblem] = [
            .wordCount(found: 2), .unknownWord(position: 5), .wordsDontFit,
            .codeLength(found: 55), .codeCharacter(position: 6), .codeChecksum,
        ]

        for problem in problems {
            let shown = SetupProblem.recoveryKeyInvalid(problem)
            #expect(shown.detail?.contains("Nothing was stored.") == true, "\(problem)")
        }
        #expect(SetupProblem.recoveryKeyInvalid(.unknownWord(position: 5)).title == "Word 5 isn’t a Recovery Key word")
        #expect(
            SetupProblem.recoveryKeyInvalid(.wordCount(found: 2)).detail
                == "It has 2 words, but a Recovery Key has 24. Nothing was stored.")
    }

    @Test func checkingAgainOnceICloudKeychainBringsTheMasterKeyPicksDrives() async {
        client.accountHas([Self.work])
        let model = await started()
        await model.checkForMasterKeyAgain()
        #expect(model.onboarding == .enterRecoveryKey)

        client.masterKeyArrives()
        await model.checkForMasterKeyAgain()

        #expect(model.onboarding == .pickDrives([Self.work]))
        #expect(client.recoveries == 0)
    }

    @Test func noDriveCanBePickedOffCompletely() async {
        client.accountHas([Self.work])
        let model = await started()
        await model.recover(recoveryKey: Self.words)

        model.setPicked("work", false)
        model.confirmPicked()

        #expect(model.onboarding == .pickDrives([Self.work]))
    }

    // MARK: Resuming

    @Test func quittingAtTheNetworkPromptResumesThereWithoutSigningIn() async {
        let model = await started()
        await model.createFirstDrive(named: "Work")

        let relaunched = await started()

        #expect(relaunched.signIn == .signedIn(Account(name: "Ada Lovelace")))
        #expect(relaunched.onboarding == .networkPrompt)
        #expect(client.created == ["Work"])
    }

    @Test(arguments: [
        { (_: MenuModel) async in },
        { (model: MenuModel) async in await model.recover(recoveryKey: MenuModelOnboardingTests.words) },
        { (model: MenuModel) async in
            await model.recover(recoveryKey: MenuModelOnboardingTests.words)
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
        await model.createFirstDrive(named: "Work")
        // Quit while the Drive is still mounting.
        await model.continuePastNetworkPrompt()

        let relaunched = await started()
        #expect(relaunched.onboarding == .opening)
        client.report("work", .mounted)
        try await waitUntil { relaunched.onboarding == nil }

        #expect(opened.urls.contains(mountpoint("work")))
    }

    @Test func drivesOfAnotherAccountLeftToMountAreNotMounted() async throws {
        let model = await started()
        await model.createFirstDrive(named: "Work")
        let other = FakeClient(account: Account(name: "Grace Hopper"))
        other.have([Self.photos])
        toggles.driveIDs = ["photos"]

        let relaunched = await started(client: other)

        #expect(relaunched.onboarding == nil)
        #expect(progress.progress == nil)
        #expect(!other.mounts.contains("work"))
    }

    // MARK: New Drive…

    @Test func aSetUpMacOffersNewDriveUnderItsDrives() async {
        client.have([Self.work])
        toggles.driveIDs = []

        let model = await started()

        #expect(
            model.menu.suffix(6) == [
                .submenu(
                    "Work", subtitle: "Not mounted",
                    [
                        .label("Open in Finder"),
                        .toggle("Mounted", isOn: false, .setMounted("work", true)),
                    ]),
                .button("New Drive…", .newDrive),
                .button("Agents…", .showAgents),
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
        client.report("photos", .mounted)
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
