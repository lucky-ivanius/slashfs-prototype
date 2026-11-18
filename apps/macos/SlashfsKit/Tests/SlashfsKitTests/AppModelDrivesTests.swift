import Foundation
import Testing

@testable import SlashfsKit

/// The menu's list of every Drive, as the state model reads it from `slashfs drive list --json`
/// and merges in what `slashfs status --json` says about the mounted ones.
@MainActor
struct AppModelDrivesTests {
    /// The Drives in fixtures/cli-json/drive-list.jsonl.
    static let archive = Drive(
        id: String(repeating: "44", count: 32), name: "Archive", mountpoint: nil,
        mountsAtLogin: true)
    static let notes = Drive(
        id: String(repeating: "33", count: 32), name: "Notes", mountpoint: nil,
        mountsAtLogin: false)
    static let photos = Drive(
        id: String(repeating: "11", count: 32), name: "Photos",
        mountpoint: "/Users/me/slashfs/Photos", mountsAtLogin: true)
    static let work = Drive(
        id: String(repeating: "22", count: 32), name: "Work",
        mountpoint: "/Users/me/slashfs/Work", mountsAtLogin: false)

    let fake: FakeCLI
    let model: AppModel

    init() throws {
        fake = try FakeCLI()
        model = AppModel(
            cli: CLI(executable: fake.executable, network: .galileo),
            desktop: FakeDesktop().desktop)
    }

    @Test func everyDriveIsListedMountedOrNotWithWhetherItMountsAtLogin() async throws {
        try fake.replay(.driveList)

        await model.readDrives()

        #expect(try fake.arguments() == ["--json", "--network", "galileo", "drive", "list"])
        #expect(model.drives == .read([Self.archive, Self.notes, Self.photos, Self.work]))
    }

    @Test func anAccountWithNoDrivesListsNone() async throws {
        try fake.replay(.driveListEmpty)

        await model.readDrives()

        #expect(model.drives == .read([]))
    }

    @Test func aMacThatIsNotSignedInSaysSoAndOffersSignIn() async throws {
        try fake.replay(.driveListNotSignedIn, then: .exit(1))
        #expect(model.offersSignIn == false)

        await model.readDrives()

        #expect(model.drives == .failed(.notSignedIn))
        #expect(model.offersSignIn)
    }

    @Test func aMacWithoutTheMasterKeySaysSo() async throws {
        try fake.replay(.driveListNoMasterKey, then: .exit(1))

        await model.readDrives()

        #expect(model.drives == .failed(.noMasterKey))
        #expect(model.offersSignIn == false)
    }

    @Test func anyOtherFailureKeepsTheCLIsMessage() async throws {
        try fake.replay(.errorJSONUnsupported, then: .exit(1))

        await model.readDrives()

        #expect(
            model.drives
                == .failed(
                    .other(
                        .command(
                            code: .jsonUnsupported,
                            message: "`slashfs cat` has no --json output yet", word: nil))))
    }

    @Test func mountedDrivesGetTheirMountsStatusAndTheRestAreNotMounted() async throws {
        try fake.replay(.statusDrives)

        await model.readStatus()

        // fixtures/cli-json/status-drives.jsonl reports Photos, and Work read-only.
        guard case .reporting("/Users/me/slashfs/Photos", let photos) = model.status.mount(of: Self.photos),
            case .reporting("/Users/me/slashfs/Work", let work) = model.status.mount(of: Self.work)
        else {
            Issue.record("unexpected status: \(model.status)")
            return
        }
        #expect(photos.pendingBytes == 1_572_864)
        #expect(work.isReadOnly)
        #expect(model.status.mount(of: Self.archive) == .notMounted)
        #expect(model.status.mount(of: Self.notes) == .notMounted)
    }

    @Test func beforeTheStatusIsReadTheListingSaysWhatIsMounted() {
        #expect(StatusState.notRead.mount(of: Self.photos) == .mounted(mountpoint: "/Users/me/slashfs/Photos"))
        #expect(StatusState.notRead.mount(of: Self.notes) == .notMounted)
    }

    @Test func theStatusIsNewerThanTheListing() {
        let notesNow = MountedDrive(
            mountpoint: "/Users/me/slashfs/Notes",
            status: DriveStatus(
                name: "Notes", isReadOnly: false, pendingBytes: 0, isPending: false,
                isCommitting: false, isBlocked: false, lastCommit: nil, lastError: nil))
        let status = StatusState.read([
            notesNow, MountedDrive(mountpoint: "/Users/me/slashfs/Work", status: nil),
        ])

        // Mounted since the listing, found by its name.
        guard case .reporting("/Users/me/slashfs/Notes", _) = status.mount(of: Self.notes) else {
            Issue.record("Notes isn't reporting")
            return
        }
        // Unmounted since the listing. Another mount of a Drive with its name, such as one on
        // the other network, isn't taken for it.
        #expect(status.mount(of: Self.photos) == .notMounted)
        let otherPhotos = MountedDrive(
            mountpoint: "/Users/me/elsewhere/Photos",
            status: DriveStatus(
                name: "Photos", isReadOnly: false, pendingBytes: 0, isPending: false,
                isCommitting: false, isBlocked: false, lastCommit: nil, lastError: nil))
        #expect(StatusState.read([otherPhotos]).mount(of: Self.photos) == .notMounted)
        #expect(status.mount(of: Self.work) == .notAnswering(mountpoint: "/Users/me/slashfs/Work"))
    }

    @Test func nothingIsListedBeforeTheFirstListing() {
        #expect(model.drives == .notRead)
        #expect(fake.hasRun == false)
    }
}
