import Foundation
import Testing

@testable import SlashfsKit

/// The menu's Drives, as the state model reads them from `slashfs status --json`.
@MainActor
struct AppModelStatusTests {
    let fake: FakeCLI
    let model: AppModel

    init() throws {
        fake = try FakeCLI()
        model = AppModel(
            cli: CLI(executable: fake.executable, network: .galileo), desktop: FakeDesktop().desktop)
    }

    @Test func aStatusWithDrivesListsEachWithItsPendingBytesAndLastCommit() async throws {
        try fake.replay(.statusDrives)

        await model.readStatus()

        // The values in fixtures/cli-json/status-drives.jsonl.
        let photos = DriveStatus(
            name: "Photos", isReadOnly: false, pendingBytes: 1_572_864, isPending: true,
            isCommitting: true, isBlocked: false,
            lastCommit: LastCommit(
                date: Date(timeIntervalSince1970: 1_763_380_000), duration: .milliseconds(4_200),
                packs: 1, packBytes: 262_144),
            lastError: nil)
        let work = DriveStatus(
            name: "Work", isReadOnly: true, pendingBytes: 0, isPending: false,
            isCommitting: false, isBlocked: false, lastCommit: nil, lastError: nil)
        #expect(
            model.status
                == .read([
                    MountedDrive(mountpoint: "/Users/me/slashfs/Photos", status: photos),
                    MountedDrive(mountpoint: "/Users/me/slashfs/Work", status: work),
                    MountedDrive(mountpoint: "/Users/me/slashfs/Old", status: nil),
                ]))
    }

    @Test func anEmptyStatusMeansNoDrivesAreMounted() async throws {
        try fake.replay(.statusEmpty)

        await model.readStatus()

        #expect(model.status == .read([]))
    }

    @Test(arguments: [Network.galileo, .mainnet])
    func theCLIIsRunWithJSONAndTheBuildsNetwork(network: Network) async throws {
        let model = AppModel(
            cli: CLI(executable: fake.executable, network: network), desktop: FakeDesktop().desktop)

        await model.readStatus()

        #expect(try fake.arguments() == ["--json", "--network", network.rawValue, "status"])
    }

    @Test func aStreamOfAnUnknownVersionIsRefused() async throws {
        try fake.replay(.unknownVersion)

        await model.readStatus()

        #expect(model.status == .failed(.unsupportedVersion(2)))
    }

    @Test func anErrorEventFailsWithItsCodeAndMessage() async throws {
        try fake.replay(.errorJSONUnsupported, then: .exit(1))

        await model.readStatus()

        #expect(
            model.status
                == .failed(
                    .command(
                        code: .jsonUnsupported, message: "`slashfs cat` has no --json output yet",
                        word: nil)))
    }

    @Test func aCLIThatExitsWithoutAFinalEventFails() async throws {
        // As a CLI that panics does: nothing on stdout, and exit status 101.
        try fake.replay(nil, then: .exit(101))

        await model.readStatus()

        #expect(model.status == .failed(.noFinalEvent(exitStatus: 101)))
    }

    @Test func aFailedReadIsReplacedByTheNextGoodOne() async throws {
        try fake.replay(.unknownVersion)
        await model.readStatus()

        try fake.replay(.statusEmpty)
        await model.readStatus()

        #expect(model.status == .read([]))
    }

    @Test func nothingIsReadBeforeTheFirstRead() {
        #expect(model.status == .notRead)
        #expect(fake.hasRun == false)
    }
}
