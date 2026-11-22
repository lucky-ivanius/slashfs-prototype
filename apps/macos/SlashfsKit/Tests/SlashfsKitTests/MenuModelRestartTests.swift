import Foundation
import SlashfsKit
import Testing

/// The app starts at login and again after a crash, clears what a crash left behind, tells
/// what a cut-short quit lost, and gets its Drives through logout (SPEC §5.7).
@MainActor
struct MenuModelRestartTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))
    let toggles = MemoryToggles(["work"])
    let loginItem = FakeLoginItem(status: .enabled)
    let preference = MemoryLaunchPreference()
    let notices = NoticeBox()

    static let work = DriveInfo(id: "work", name: "Work")
    static let photos = DriveInfo(id: "photos", name: "Photos")

    init() {
        client.have([Self.work, Self.photos])
    }

    func model(isJob: Bool = true) -> MenuModel {
        let notices = notices
        return MenuModel(
            client: client, toggles: toggles, progress: MemoryOnboarding(),
            format: MenuFormat(locale: Locale(identifier: "en_GB"), timeZone: .gmt),
            launchAtLogin: LaunchAtLoginSetup(item: loginItem, preference: preference, isJob: isJob),
            notify: { notices.all.append($0) },
            openURL: { _ in })
    }

    // MARK: A start after a crash

    @Test func aStartClearsDeadMountsBeforeItReadsTheKeychain() async {
        let model = model()

        await model.start()

        #expect(client.startCalls.prefix(2) == ["clearDeadMounts", "account"])
    }

    @Test func aStartTellsWhatTheLastRunLostOnEachDriveBeforeMountingIt() async {
        client.lostOnLastRun("work", bytes: 12_400_000)
        client.lostOnLastRun("photos", bytes: 0)
        let model = model()

        await model.start()

        #expect(
            notices.all == [
                Notice(
                    id: "lost-photos", title: "Changes to Photos weren’t uploaded",
                    body: "Changes to file names or folders were lost when slashfs stopped before uploading them."),
                Notice(
                    id: "lost-work", title: "Changes to Work weren’t uploaded",
                    body: "12.4 MB of changes were lost when slashfs stopped before uploading them."),
            ])
        #expect(client.startCalls.firstIndex(of: "takeLostPending:work")! < client.startCalls.firstIndex(of: "mount:work")!)
    }

    @Test func eachLossIsToldOnce() async throws {
        client.lostOnLastRun("work", bytes: 5)
        let model = model()
        await model.start()

        await model.signOut()
        let signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isWaitingForBrowser }
        client.browserComesBack(with: .success(Account(name: "Ada Lovelace")))
        await signingIn.value

        #expect(notices.all.map(\.id) == ["lost-work"])
    }

    @Test func aStartWithNothingLostTellsNothing() async {
        let model = model()

        await model.start()

        #expect(notices.all.isEmpty)
        #expect(client.startCalls.contains("takeLostPending:work"))
    }

    // MARK: Logout

    @Test func loggingOutGivesTheDrivesTheirTimeThenQuitsWithoutAsking() async throws {
        let model = model()
        await model.start()
        client.report("work", .writable, pendingBytes: 12_400_000, pending: true)
        try await waitUntil { model.showsBadge }
        client.holdUnmountingAll()

        let quitting = Task { await model.quitForLogout(within: .seconds(45)) }
        try await waitUntil { client.isUnmountingAll }

        #expect(client.deadlines == [45])
        #expect(client.calls == ["giveUpPendingAfter", "unmountAll"])
        #expect(model.isQuitting)
        client.letUnmountingAllFinish()
        await quitting.value
        #expect(client.discards == 0, "what is left is kept on record, not discarded")
    }

    @Test func loggingOutWhileAQuitWaitsEndsTheSameWaitByTheDeadline() async throws {
        let model = model()
        await model.start()
        client.report("work", .writable, pendingBytes: 5, pending: true)
        try await waitUntil { model.showsBadge }
        client.holdUnmountingAll()
        let quitting = Task { await model.quit() }
        try await waitUntil { client.isUnmountingAll }

        let loggingOut = Task { await model.quitForLogout(within: .seconds(40)) }
        try await waitUntil { client.deadlines == [40] }
        client.letUnmountingAllFinish()
        await loggingOut.value
        await quitting.value

        #expect(client.unmountAlls == 1)
    }

    // MARK: Launch at login

    @Test func launchAtLoginIsOnByDefault() async {
        let model = model()

        await model.start()

        #expect(model.launchAtLogin == .on)
        #expect(model.launchAtLoginDetail == "Opens at login, and again if it crashes")
    }

    @Test func turningLaunchAtLoginOffInTheJobLetsGoOfItOnlyAtQuit() {
        let model = model(isJob: true)
        model.refreshLaunchAtLogin()

        model.setLaunchAtLogin(false)

        // Letting go of the job now would stop this very copy.
        #expect(loginItem.unregisters == 0)
        #expect(!preference.wantsLaunchAtLogin)
        #expect(model.launchAtLogin == .off)
        #expect(model.launchAtLoginDetail == "Opens only when you open it")

        model.stopLaunchingAtLoginIfTurnedOff()

        #expect(loginItem.unregisters == 1)
        #expect(loginItem.status == .notRegistered)
    }

    @Test func turningLaunchAtLoginOffInAnotherCopyLetsGoOfItAtOnce() {
        let model = model(isJob: false)

        model.setLaunchAtLogin(false)

        #expect(loginItem.unregisters == 1)
        #expect(model.launchAtLogin == .off)
    }

    @Test func turningLaunchAtLoginOnRegistersTheJob() {
        loginItem.status = .notRegistered
        preference.wantsLaunchAtLogin = false
        let model = model(isJob: false)
        model.refreshLaunchAtLogin()
        #expect(model.launchAtLogin == .off)

        model.setLaunchAtLogin(true)

        #expect(loginItem.registers == 1)
        #expect(preference.wantsLaunchAtLogin)
        #expect(model.launchAtLogin == .on)
    }

    @Test func aRefusedRegistrationSaysWhyAndStaysOff() {
        loginItem.status = .notRegistered
        loginItem.registerFailure = TestError("Operation not permitted")
        let model = model(isJob: false)

        model.setLaunchAtLogin(true)

        #expect(model.launchAtLogin == .off)
        #expect(model.launchAtLoginProblemLines == ["Couldn’t change Launch at login", "Operation not permitted"])
    }

    @Test func launchAtLoginTurnedOffInSystemSettingsAsksForItThere() {
        loginItem.status = .requiresApproval
        let model = model()
        model.refreshLaunchAtLogin()

        #expect(model.launchAtLogin == .needsApproval)
        #expect(model.launchAtLoginDetail == "Allow slashfs in System Settings › Login Items")
        model.openLoginItems()
        #expect(loginItem.settingsOpened == 1)
    }

    @Test func turningLaunchAtLoginBackOnWhenSystemSettingsTurnedItOffOpensSystemSettings() {
        loginItem.status = .requiresApproval
        preference.wantsLaunchAtLogin = false
        let model = model(isJob: false)

        model.setLaunchAtLogin(true)

        #expect(loginItem.registers == 0)
        #expect(loginItem.settingsOpened == 1)
        #expect(model.launchAtLogin == .needsApproval)
    }

    @Test func quittingLeavesAJobTheUserWantsAlone() {
        let model = model(isJob: true)

        model.stopLaunchingAtLoginIfTurnedOff()

        #expect(loginItem.unregisters == 0)
    }
}

/// Which copy of the app runs at launch (SPEC §5.7): only one copy runs, and a copy opened
/// from Finder hands off to the job before it touches the Keychain or a mount.
struct LaunchDecisionTests {
    @Test(arguments: [
        // The job's copy runs, unless the user turned it off or another copy is running.
        (true, true, LoginItemStatus.enabled, false, LaunchDecision.run),
        (true, false, .enabled, false, .unregisterAndStop),
        (true, false, .enabled, true, .unregisterAndStop),
        (true, true, .enabled, true, .stop),
        // A copy opened from Finder hands off to the job, registering it first if need be.
        (false, true, .enabled, false, .handOff),
        (false, true, .notRegistered, false, .registerAndHandOff),
        // It runs itself when the job is off or macOS won't run it.
        (false, false, .notRegistered, false, .run),
        (false, false, .enabled, false, .run),
        (false, true, .requiresApproval, false, .run),
        (false, true, .notFound, false, .run),
        // A second copy never runs next to the first.
        (false, true, .enabled, true, .stop),
        (false, false, .notRegistered, true, .stop),
    ])
    func decision(
        isJob: Bool, wants: Bool, status: LoginItemStatus, anotherCopyRuns: Bool, expected: LaunchDecision
    ) {
        #expect(
            LaunchDecision.forThisCopy(
                isJob: isJob, wantsLaunchAtLogin: wants, status: status, anotherCopyRuns: anotherCopyRuns)
                == expected)
    }

    @MainActor @Test func aCopyThatHandsOffStartsTheJobAndStops() {
        let item = FakeLoginItem(status: .enabled)

        #expect(!LaunchDecision.handOff.carryOut(with: item))
        #expect(item.kickstarts == 1)
        #expect(item.registers == 0)
    }

    @MainActor @Test func theFirstLaunchRegistersTheJobBeforeHandingOff() {
        let item = FakeLoginItem(status: .notRegistered)

        #expect(!LaunchDecision.registerAndHandOff.carryOut(with: item))
        #expect(item.registers == 1)
        #expect(item.status == .enabled)
    }

    @MainActor @Test func aJobLaunchdRefusesIsRegisteredAgainBeforeHandingOff() {
        let item = FakeLoginItem(status: .enabled)
        item.kickstartResults = [false, true]

        #expect(!LaunchDecision.handOff.carryOut(with: item))
        #expect(item.unregisters == 1)
        #expect(item.registers == 1)
        #expect(item.kickstarts == 2)
    }

    @MainActor @Test func aCopyThatCantHandOffRunsTheAppItself() {
        let item = FakeLoginItem(status: .enabled)
        item.kickstartResults = [false, false]

        #expect(LaunchDecision.handOff.carryOut(with: item))
    }

    @MainActor @Test func aJobTheUserTurnedOffUnregistersAndStops() {
        let item = FakeLoginItem(status: .enabled)

        #expect(!LaunchDecision.unregisterAndStop.carryOut(with: item))
        #expect(item.unregisters == 1)
        #expect(item.kickstarts == 0)
    }

    @MainActor @Test func onlyRunRunsTheApp() {
        #expect(LaunchDecision.run.carryOut(with: FakeLoginItem(status: .enabled)))
        #expect(!LaunchDecision.stop.carryOut(with: FakeLoginItem(status: .enabled)))
    }
}

/// The notices the model posted, in order.
@MainActor
final class NoticeBox {
    var all: [Notice] = []
}

struct TestError: Error, CustomStringConvertible {
    let description: String

    init(_ description: String) {
        self.description = description
    }
}

/// The login job, in memory.
@MainActor
final class FakeLoginItem: LoginItem {
    var status: LoginItemStatus
    var registerFailure: (any Error)?
    /// What each `kickstart()` returns, in order; once used up, it succeeds.
    var kickstartResults: [Bool] = []
    private(set) var kickstarts = 0
    private(set) var registers = 0
    private(set) var unregisters = 0
    private(set) var settingsOpened = 0

    init(status: LoginItemStatus) {
        self.status = status
    }

    func register() throws {
        registers += 1
        if let registerFailure { throw registerFailure }
        status = .enabled
    }

    func unregister() throws {
        unregisters += 1
        status = .notRegistered
    }

    func kickstart() -> Bool {
        kickstarts += 1
        return kickstartResults.isEmpty ? true : kickstartResults.removeFirst()
    }

    func openSystemSettings() {
        settingsOpened += 1
    }
}

/// The Launch at login setting, in memory, on as it is by default.
@MainActor
final class MemoryLaunchPreference: LaunchPreference {
    var wantsLaunchAtLogin = true
}
