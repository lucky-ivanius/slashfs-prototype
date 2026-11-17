import Foundation
import Testing

@testable import SlashfsKit

/// Onboarding's sign-in, as the state model runs `slashfs session` and `slashfs login`.
@MainActor
struct AppModelSignInTests {
    /// The sign-in URL in the `login-*.jsonl` recordings.
    static let recordedURL = URL(
        string: "https://clerk.slashfs.example/oauth/authorize?response_type=code"
            + "&client_id=slashfs-cli-test&redirect_uri=http%3A%2F%2F127.0.0.1%3A52790%2Fcallback"
            + "&scope=offline_access&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
            + "&code_challenge_method=S256&state=2c7XqvPqk4D0b0mJ7nH3Ww")!

    let fake: FakeCLI
    let desktop: FakeDesktop
    let model: AppModel

    init() throws {
        fake = try FakeCLI()
        desktop = FakeDesktop()
        model = AppModel(
            cli: CLI(executable: fake.executable, network: .galileo), desktop: desktop.desktop)
    }

    @Test func aMacWithASessionIsSignedIn() async throws {
        try fake.replay(.sessionSignedIn)

        await model.readSignIn()

        #expect(model.signIn == .signedIn)
        #expect(try fake.arguments() == ["--json", "--network", "galileo", "session"])
    }

    @Test func aMacWithoutASessionIsSignedOut() async throws {
        try fake.replay(.sessionSignedOut)

        await model.readSignIn()

        #expect(model.signIn == .signedOut)
    }

    @Test func signingInOpensTheURLInTheBrowserThenBringsTheAppToTheFrontSignedIn() async throws {
        try fake.replay(.loginSignedIn)

        await model.signInWithBrowser()

        #expect(try fake.arguments() == ["--json", "--network", "galileo", "login"])
        #expect(desktop.openedURLs == [Self.recordedURL])
        #expect(desktop.timesBroughtToFront == 1)
        #expect(model.signIn == .signedIn)
    }

    @Test(arguments: [
        (Recording.loginTimedOut, SignInFailure.timedOut),
        (.loginNotInvited, .notInvited),
    ])
    func aSignInThatFailsSaysWhyAndStaysInTheBackground(
        recording: Recording, failure: SignInFailure
    ) async throws {
        try fake.replay(recording, then: .exit(1))

        await model.signInWithBrowser()

        #expect(model.signIn == .failed(failure))
        #expect(desktop.openedURLs == [Self.recordedURL])
        #expect(desktop.timesBroughtToFront == 0)
    }

    @Test func aFailedSignInCanBeTriedAgain() async throws {
        try fake.replay(.loginNotInvited, then: .exit(1))
        await model.signInWithBrowser()

        try fake.replay(.loginSignedIn)
        await model.signInWithBrowser()

        #expect(model.signIn == .signedIn)
    }

    @Test(.timeLimit(.minutes(1)))
    func cancellingWhileTheBrowserIsOpenStopsTheCLIAndSignsOut() async throws {
        try fake.replay(.loginCancelled, then: .hang)
        let signIn = Task { await model.signInWithBrowser() }
        while model.signIn != .waitingForBrowser {
            try await Task.sleep(for: .milliseconds(10))
        }

        signIn.cancel()
        await signIn.value

        #expect(model.signIn == .signedOut)
        #expect(try fake.isRunning() == false)
        #expect(desktop.openedURLs == [Self.recordedURL])
        #expect(desktop.timesBroughtToFront == 0)
    }

    @Test(arguments: [
        (SignInState.notRead, false), (.signedOut, true), (.openingBrowser, false),
        (.waitingForBrowser, false), (.signedIn, false), (.failed(.notInvited), true),
    ])
    func onlyASignedOutMacOrAFailedSignInNeedsSignIn(state: SignInState, needsSignIn: Bool) {
        #expect(state.needsSignIn == needsSignIn)
    }

    @Test func nothingIsReadBeforeTheFirstRead() {
        #expect(model.signIn == .notRead)
        #expect(fake.hasRun == false)
    }
}
