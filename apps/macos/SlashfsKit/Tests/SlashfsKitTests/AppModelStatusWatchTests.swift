import Foundation
import Testing

@testable import SlashfsKit

/// Live status: the state model runs `slashfs status --json --watch` while the menu or a
/// window is open, and reads `slashfs status --json` every so often otherwise.
@MainActor
struct AppModelStatusWatchTests {
    static let watch = ["--json", "--network", "galileo", "status", "--watch"]
    static let read = ["--json", "--network", "galileo", "status"]

    let fake: FakeCLI
    let model: AppModel

    init() throws {
        fake = try FakeCLI()
        model = AppModel(
            cli: CLI(executable: fake.executable, network: .galileo),
            desktop: FakeDesktop().desktop)
    }

    /// Starts keeping the status current, reading it every `interval` while nothing is
    /// shown. Cancel the task, and wait for it, to stop.
    private func keepStatusCurrent(refreshingEvery interval: Duration = .seconds(60))
        -> Task<Void, Never>
    {
        Task { await model.keepStatusCurrent(refreshingEvery: interval) }
    }

    /// The runs of `status --watch` so far.
    private func watches() throws -> Int {
        try fake.runs().filter { $0 == Self.watch }.count
    }

    @Test(.timeLimit(.minutes(1)))
    func whileTheMenuIsOpenEachReportUpdatesTheStatusUntilTheLast() async throws {
        try fake.replayWatch(.statusWatchCommit, then: .hang)
        let keeping = keepStatusCurrent()

        model.surfaceAppeared("menu")

        // The last report in fixtures/cli-json/status-watch-commit.jsonl: the Commit landed.
        let landed = DriveStatus(
            name: "Photos", isReadOnly: false, pendingBytes: 0, isPending: false,
            isCommitting: false, isBlocked: false,
            lastCommit: LastCommit(
                date: Date(timeIntervalSince1970: 1_763_380_000), duration: .milliseconds(4_200),
                packs: 1, packBytes: 262_144),
            lastError: nil)
        try await waitUntil {
            model.status == .read([MountedDrive(mountpoint: "/Users/me/slashfs/Photos", status: landed)])
        }
        #expect(try watches() == 1)
        keeping.cancel()
        await keeping.value
        #expect(try fake.isWatching() == false)
    }

    @Test(.timeLimit(.minutes(1)))
    func aDriveThatTurnsBlockedSaysWhyInTheCLIsWords() async throws {
        try fake.replayWatch(.statusWatchBlocked, then: .hang)
        let keeping = keepStatusCurrent()
        model.surfaceAppeared("menu")

        try await waitUntil {
            guard case .read(let drives) = model.status else { return false }
            return drives.first?.status?.isBlocked == true
        }

        guard case .read(let drives) = model.status, let work = drives.first?.status else {
            Issue.record("no status")
            return
        }
        #expect(
            work.condition
                == .blocked(
                    reason:
                        "this device no longer holds the Drive's Writer Lease: another device took it over"
                ))
        keeping.cancel()
        await keeping.value
    }

    @Test(.timeLimit(.minutes(1)))
    func closingTheMenuStopsTheWatchAndGoesBackToReadingTheStatus() async throws {
        let keeping = keepStatusCurrent(refreshingEvery: .milliseconds(50))
        model.surfaceAppeared("menu")
        try await waitUntil { try fake.isWatching() }

        model.surfaceDisappeared("menu")

        try await waitUntil { try fake.isWatching() == false }
        let runsSoFar = try fake.runs().count
        try await waitUntil { try fake.runs().count > runsSoFar }
        #expect(try fake.runs().last == Self.read)
        keeping.cancel()
        await keeping.value
    }

    @Test(.timeLimit(.minutes(1)))
    func theWatchKeepsRunningWhileAnyWindowIsStillOpen() async throws {
        // Reading every 20 ms, a switch to reading when the menu closes would show at once.
        let keeping = keepStatusCurrent(refreshingEvery: .milliseconds(20))
        model.surfaceAppeared("menu")
        model.surfaceAppeared("onboarding")
        try await waitUntil { try fake.isWatching() }
        let runsSoFar = try fake.runs()

        model.surfaceDisappeared("menu")
        model.surfaceDisappeared("not-open")
        // Nothing should happen, so there is no event to wait for: give it 200 ms.
        try await Task.sleep(for: .milliseconds(200))

        #expect(try fake.isWatching())
        #expect(try fake.runs() == runsSoFar)
        model.surfaceDisappeared("onboarding")
        try await waitUntil { try fake.isWatching() == false }
        keeping.cancel()
        await keeping.value
    }

    @Test(.timeLimit(.minutes(1)))
    func whileNothingIsShownTheStatusIsReadEveryIntervalAndNeverWatched() async throws {
        let keeping = keepStatusCurrent(refreshingEvery: .milliseconds(20))

        try await waitUntil { try fake.runs().count >= 3 }

        keeping.cancel()
        await keeping.value
        #expect(try fake.runs().allSatisfy { $0 == Self.read })
        #expect(model.status == .read([]))
    }

    @Test(.timeLimit(.minutes(1)))
    func aWatchThatStopsByItselfIsStartedAgain() async throws {
        try fake.replayWatch(.statusWatchCommit, then: .exit(0))
        let keeping = keepStatusCurrent()
        model.surfaceAppeared("menu")

        try await waitUntil { try watches() >= 2 }

        keeping.cancel()
        await keeping.value
    }

    @Test(.timeLimit(.minutes(1)))
    func aLaterKeeperReplacesTheEarlierOneWhichReturns() async throws {
        let first = keepStatusCurrent()
        try await waitUntil { try fake.runs().isEmpty == false }
        let second = keepStatusCurrent()

        await first.value
        model.surfaceAppeared("menu")

        try await waitUntil { try fake.isWatching() }
        second.cancel()
        await second.value
        #expect(try fake.isWatching() == false)
    }
}
