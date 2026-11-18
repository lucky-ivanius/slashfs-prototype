import SlashfsKit
import SwiftUI

/// Onboarding once this Mac is signed in: "Set Up slashfs" with the first Drive's name, or
/// "I Already Have a Recovery Phrase".
struct SetupChoiceView: View {
    let model: AppModel
    /// Called with the first Drive's name once slashfs is set up.
    let madeDrive: (String) -> Void
    let recover: () -> Void

    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "externaldrive.badge.plus")
                .font(.largeTitle)
                .foregroundStyle(.tint)
                .accessibilityHidden(true)
            Text("Set Up slashfs")
                .font(.title)
            Text(
                """
                Name your first Drive. slashfs makes your Master Key, and shows it once as a \
                Recovery Phrase for you to write down.
                """
            )
            .multilineTextAlignment(.center)
            .foregroundStyle(.secondary)
        }
        DriveNameForm(
            model: model, initialName: AppModel.defaultDriveName, submitTitle: "Set Up slashfs",
            made: madeDrive)
        Divider()
        VStack(spacing: 4) {
            Text("Already using slashfs on another Mac?")
                .foregroundStyle(.secondary)
            Button("I Already Have a Recovery Phrase", action: recover)
        }
    }
}
