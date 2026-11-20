import SlashfsKit
import Testing

@MainActor
struct MenuModelSignOutTests {
    let client = FakeClient(account: Account(name: "Ada Lovelace"))

    func signedIn() async -> MenuModel {
        let model = MenuModel(client: client, toggles: MemoryToggles(), progress: MemoryOnboarding(), openURL: { _ in })
        await model.start()
        return model
    }

    @Test func signingOutDeletesTheSessionAndOffersSignIn() async throws {
        let model = await signedIn()

        await model.signOut()

        #expect(client.signOuts == 1)
        #expect(try await client.account() == nil)
        #expect(model.menu == [.button("Sign In…", .signIn)])
    }

    @Test func aFailedSignOutStaysSignedInAndSaysWhy() async {
        client.failSigningOut(with: .Failed(detail: "deleting the sign-in session from the Keychain"))
        let model = await signedIn()

        await model.signOut()

        #expect(
            model.menu == [
                .label("Sign-out didn't complete"),
                .label("deleting the sign-in session from the Keychain"),
                .label("All changes uploaded"), .divider,
                .button("Continue Setup…", .showOnboarding), .label("No Drives yet"), .divider,
                .label("Ada Lovelace"), .button("Sign Out", .signOut),
            ])
    }

    @Test func aKeychainThatCantBeReadSaysSoAndOffersSignIn() async {
        client.failReadingTheAccount(with: .Failed(detail: "reading the sign-in session"))
        let model = MenuModel(client: client, toggles: MemoryToggles(), progress: MemoryOnboarding(), openURL: { _ in })

        await model.start()

        #expect(
            model.menu == [
                .label("slashfs couldn't read the Keychain"), .label("reading the sign-in session"),
                .button("Sign In…", .signIn),
            ])
    }

    @Test func untilTheKeychainIsReadTheMenuSaysItIsChecking() {
        let model = MenuModel(client: client, toggles: MemoryToggles(), progress: MemoryOnboarding(), openURL: { _ in })

        #expect(model.menu == [.label("Checking sign-in…")])
    }

    @Test func anAppWhoseClientCantStartSaysWhyAndOffersNothing() async {
        let model = MenuModel(
            unavailable: ClientError.Failed(detail: "A required entitlement is not present."))

        await model.start()
        await model.startSignIn()

        #expect(
            model.menu == [
                .label("slashfs couldn't start"), .label("A required entitlement is not present."),
            ])
    }
}
