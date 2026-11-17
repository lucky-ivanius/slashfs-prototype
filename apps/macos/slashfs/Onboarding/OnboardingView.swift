import SlashfsKit
import SwiftUI

/// The onboarding window: it signs this Mac in. Setup comes after sign-in in a later
/// version; until then it ends at "Signed in".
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
                SignedInView(close: close)
            }
        }
        .padding(32)
        .frame(width: 440)
        .sheet(isPresented: $isSigningIn) {
            SignInWaitingSheet(signIn: model.signIn, cancel: cancelSignIn)
        }
        .task {
            await closeIfAlreadySignedIn()
        }
        .task(id: isSigningIn) {
            await signInIfStarted()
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
        if Task.isCancelled == false {
            isSigningIn = false
        }
    }

    /// Onboarding has nothing to do on a Mac that is already signed in, as when macOS opens
    /// the window at launch.
    private func closeIfAlreadySignedIn() async {
        if model.signIn == .notRead {
            await model.readSignIn()
        }
        if model.signIn == .signedIn {
            close()
        }
    }
}
