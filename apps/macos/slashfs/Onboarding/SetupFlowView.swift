import SlashfsKit
import SwiftUI

/// Onboarding once this Mac is signed in. A Mac that can already open the user's Drives is
/// done. Otherwise the user sets slashfs up, which shows the Recovery Phrase in its sheet,
/// or enters the Recovery Phrase they have.
struct SetupFlowView: View {
    let model: AppModel
    let close: () -> Void

    @State private var step = SetupStep.choosing

    var body: some View {
        VStack(spacing: 20) {
            switch step {
            case .choosing:
                switch model.drives {
                case .notRead:
                    ProgressView("Checking your Drives…")
                case .read(let drives) where drives.isEmpty == false:
                    SignedInView(close: close)
                case .read, .failed:
                    SetupChoiceView(model: model, madeDrive: madeDrive, recover: startRecovery)
                }
            case .recovering:
                RecoveryView(model: model, back: backToChoice, recovered: recovered)
            case .finished(let finish):
                SetupFinishedView(finish: finish, close: close)
            }
        }
        .recoveryPhraseSheet(model: model)
        .onChange(of: model.drives == .failed(.noMasterKey), initial: true) { _, needsPhrase in
            startRecoveryIfNeeded(needsPhrase)
        }
    }

    /// A Mac without the Master Key for the account's Drives can only recover, so it starts
    /// there, as when the menu's "Enter Recovery Phrase…" opens onboarding. "Back" still
    /// leads to setting up.
    private func startRecoveryIfNeeded(_ needsPhrase: Bool) {
        if needsPhrase, step == .choosing {
            step = .recovering
        }
    }

    private func madeDrive(_ name: String) {
        step = .finished(.madeDrive(name: name))
    }

    private func startRecovery() {
        step = .recovering
    }

    private func backToChoice() {
        step = .choosing
    }

    private func recovered() {
        step = .finished(.recovered)
    }
}
