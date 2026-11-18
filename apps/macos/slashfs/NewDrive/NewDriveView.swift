import SlashfsKit
import SwiftUI

/// The "New Drive…" window: makes a Drive by name. If that also sets slashfs up, as the
/// first Drive of an account does, the window stays until the Recovery Phrase is written
/// down.
struct NewDriveView: View {
    let model: AppModel

    /// Whether the Drive is made, so the window closes once no Recovery Phrase is shown.
    @State private var isMade = false

    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text("New Drive")
                .font(.title2)
            Text("Give the Drive a name. It's only ever stored encrypted.")
                .foregroundStyle(.secondary)
            DriveNameForm(model: model, submitTitle: "Make Drive", made: driveMade)
        }
        .padding(24)
        .frame(width: 380)
        .recoveryPhraseSheet(model: model)
        .onChange(of: model.recoveryPhrase == nil) {
            closeIfDone()
        }
        .onAppear {
            model.surfaceAppeared(WindowID.newDrive)
        }
        .onDisappear {
            model.surfaceDisappeared(WindowID.newDrive)
        }
    }

    private func driveMade(_: String) {
        isMade = true
        closeIfDone()
    }

    private func closeIfDone() {
        guard isMade, model.recoveryPhrase == nil else { return }
        dismissWindow(id: WindowID.newDrive)
    }
}
