import Foundation
import SlashfsKit
import Testing

@MainActor
struct MenuModelSignInTests {
    let client = FakeClient()
    let opened = OpenedPages()

    func model(client: FakeClient? = nil) -> MenuModel {
        MenuModel(client: client ?? self.client, toggles: MemoryToggles(), progress: MemoryOnboarding(), openURL: opened.open)
    }

    @Test func aMacNobodyIsSignedInToOffersSignIn() async {
        let model = model()

        await model.start()

        #expect(model.signIn == .signedOut)
        #expect(model.menu == [.button("Sign In…", .signIn)])
    }

    @Test func aSignedInMacShowsTheAccountWithSignOut() async {
        let model = model(client: FakeClient(account: Account(name: "Ada Lovelace")))

        await model.start()

        #expect(
            model.menu == [
                .label("All changes uploaded"), .divider,
                .button("Continue Setup…", .showOnboarding), .label("No Drives yet"), .divider,
                .label("Ada Lovelace"), .button("Sign Out", .signOut),
            ])
    }

    @Test func anAccountWithNoNameShowsThatThisMacIsSignedIn() async {
        let model = model(client: FakeClient(account: Account(name: nil)))

        await model.start()

        #expect(model.menu.suffix(2) == [.label("Signed in"), .button("Sign Out", .signOut)])
    }
}

extension MenuModelSignInTests {
    /// Starts a sign-in on a signed-out model, and waits until it waits for the browser.
    func signingIn(_ model: MenuModel) async throws -> Task<Void, Never> {
        await model.start()
        let signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isWaitingForBrowser }
        return signingIn
    }

    @Test func signingInOpensTheSignInPageAndWaitsWithCancel() async throws {
        let model = model()

        let signingIn = try await signingIn(model)

        #expect(opened.urls == [URL(string: FakeClient.signInPage)!])
        #expect(model.signIn == .waitingForBrowser)
        #expect(
            model.menu == [
                .label("Finish signing in in your browser…"),
                .label("Only invited accounts can sign in"),
                .button("Cancel", .cancelSignIn),
            ])
        model.cancelSignIn()
        await signingIn.value
    }

    @Test func finishingInTheBrowserShowsTheAccount() async throws {
        let model = model()
        let signingIn = try await signingIn(model)

        client.browserComesBack(with: .success(Account(name: "Ada Lovelace")))
        await signingIn.value

        #expect(model.signIn == .signedIn(Account(name: "Ada Lovelace")))
        #expect(model.menu.suffix(2) == [.label("Ada Lovelace"), .button("Sign Out", .signOut)])
    }

    @Test func cancelStopsTheClientsSignInAndOffersSignInAgain() async throws {
        let model = model()
        let signingIn = try await signingIn(model)

        model.cancelSignIn()

        #expect(client.cancels == 1)
        #expect(!client.isListening)
        #expect(model.menu == [.button("Sign In…", .signIn)])
        await signingIn.value
        #expect(model.signIn == .signedOut)
        #expect(model.problem == nil)
    }

    @Test func cancellingWhileTheSignInBeginsLeavesNothingListening() async throws {
        client.holdBeginningSignIn()
        let model = model()
        await model.start()
        let signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isBeginningSignIn }

        model.cancelSignIn()
        client.letSignInBegin()
        await signingIn.value

        #expect(!client.isListening)
        #expect(opened.urls.isEmpty)
        #expect(model.signIn == .signedOut)
    }

    @Test func aSignInNobodyFinishesSaysTheInviteListMayBeWhy() async throws {
        let model = model()
        let signingIn = try await signingIn(model)

        client.browserComesBack(with: .failure(.SignInTimedOut))
        await signingIn.value

        #expect(
            model.menu == [
                .label("Sign-in timed out"),
                .label("An account that isn't on the invite list can't finish"),
                .button("Sign In…", .signIn),
            ])
    }

    @Test func aSignInDeclinedInTheBrowserSaysSo() async throws {
        let model = model()
        let signingIn = try await signingIn(model)

        client.browserComesBack(with: .failure(.SignInDeclined(reason: "The user denied access")))
        await signingIn.value

        #expect(
            model.menu == [
                .label("Sign-in was declined in the browser"), .button("Sign In…", .signIn),
            ])
    }

    @Test func anyOtherSignInFailureShowsTheClientsDetail() async throws {
        let model = model()
        let signingIn = try await signingIn(model)

        client.browserComesBack(with: .failure(.Failed(detail: "could not reach Clerk")))
        await signingIn.value

        #expect(
            model.menu == [
                .label("Sign-in didn't complete"), .label("could not reach Clerk"),
                .button("Sign In…", .signIn),
            ])
    }

    @Test func aSignInThatCantBeginOpensNothingAndSaysWhy() async {
        client.failBeginningSignIn(with: .Failed(detail: "listening for the sign-in"))
        let model = model()
        await model.start()

        await model.startSignIn()

        #expect(opened.urls.isEmpty)
        #expect(model.problem == .signInFailed("listening for the sign-in"))
        #expect(model.signIn == .signedOut)
    }

    @Test func aNewSignInClearsTheLastProblem() async throws {
        let model = model()
        var signingIn = try await signingIn(model)
        client.browserComesBack(with: .failure(.SignInTimedOut))
        await signingIn.value

        signingIn = Task { await model.startSignIn() }
        try await waitUntil { client.isWaitingForBrowser }

        #expect(model.problem == nil)
        model.cancelSignIn()
        await signingIn.value
    }

    @Test func aLongDetailIsCutToFitTheMenu() async throws {
        let model = model()
        let signingIn = try await signingIn(model)

        client.browserComesBack(with: .failure(.Failed(detail: String(repeating: "x", count: 200))))
        await signingIn.value

        #expect(model.menu[1] == .label(String(repeating: "x", count: 79) + "…"))
    }
}

/// The pages the model asked the browser to open.
@MainActor
final class OpenedPages {
    private(set) var urls: [URL] = []

    func open(_ url: URL) {
        urls.append(url)
    }
}
