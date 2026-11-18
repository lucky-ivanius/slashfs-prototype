import SlashfsKit
import SwiftUI

/// The onboarding window: it signs this Mac in, then sets slashfs up with a first Drive and
/// its Recovery Phrase, or puts the Master Key back from the Recovery Phrase the user has.
struct OnboardingView: View {
    let model: AppModel

    /// Whether a sign-in is running. Setting it starts `slashfs login`. Clearing it, with
    /// Cancel or by closing the window, cancels the task, which stops the CLI.
    @State private var isSigningIn = false

    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(spacing: 20) {
            switch model.signIn {
            case .notRead:
                ProgressView("Checking whether this Mac is signed in…")
            case .signedOut, .openingBrowser, .waitingForBrowser:
                SignInPrompt(signIn: startSignIn)
            case .failed(let failure):
                SignInFailedView(failure: failure, tryAgain: startSignIn)
            case .signedIn:
                SetupFlowView(model: model, close: close)
            }
        }
        .padding(32)
        .frame(width: 440)
        .sheet(isPresented: $isSigningIn) {
            SignInWaitingSheet(signIn: model.signIn, cancel: cancelSignIn)
        }
        .task {
            await closeIfAlreadySetUp()
        }
        .task(id: isSigningIn) {
            await signInIfStarted()
        }
        .task(id: model.signIn == .signedIn) {
            await askToAllowNotificationsOnceSignedIn()
        }
        .onAppear {
            model.surfaceAppeared(WindowID.onboarding)
        }
        .onDisappear {
            model.surfaceDisappeared(WindowID.onboarding)
        }
    }

    private func startSignIn() {
        isSigningIn = true
    }

    private func cancelSignIn() {
        isSigningIn = false
    }

    private func close() {
        dismissWindow(id: WindowID.onboarding)
    }

    private func signInIfStarted() async {
        guard isSigningIn else { return }
        await model.signInWithBrowser()
        // A cancelled sign-in has already been cleared, and a new one may have started.
        guard Task.isCancelled == false else { return }
        isSigningIn = false
        if model.signIn == .signedIn {
            // Whether this account's Drives open here decides what setup asks.
            await model.readDrives()
        }
    }

    /// Asked during onboarding, so the CLI's first notification, such as changes lost at a
    /// logout, isn't dropped.
    private func askToAllowNotificationsOnceSignedIn() async {
        guard model.signIn == .signedIn else { return }
        await model.askToAllowNotifications()
    }

    /// Onboarding has nothing to do on a Mac that is signed in and already opens the user's
    /// Drives, as when macOS opens the window at launch. On one that is signed in but not set
    /// up, as when the menu opens it to enter the Recovery Phrase, it goes on to setup.
    private func closeIfAlreadySetUp() async {
        if model.signIn == .notRead {
            await model.readSignIn()
        }
        guard model.signIn == .signedIn else { return }
        await model.readDrives()
        if case .read(let drives) = model.drives, drives.isEmpty == false {
            close()
        }
    }
}
