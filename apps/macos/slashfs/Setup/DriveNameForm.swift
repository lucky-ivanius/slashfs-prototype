import SlashfsKit
import SwiftUI

/// A Drive name and the button that makes the Drive with `slashfs init`, with why it couldn't
/// be made, in plain words. Onboarding and "New Drive…" both use it.
struct DriveNameForm: View {
    let model: AppModel
    let submitTitle: LocalizedStringKey
    /// Called with the Drive's name once it is made.
    let made: (String) -> Void

    @State private var name: String
    /// The name being made. Setting it starts `slashfs init`; closing the window cancels the
    /// task, which stops the CLI.
    @State private var making: String?
    @State private var failure: MakeDriveFailure?

    init(
        model: AppModel, initialName: String = "", submitTitle: LocalizedStringKey,
        made: @escaping (String) -> Void
    ) {
        self.model = model
        self.submitTitle = submitTitle
        self.made = made
        _name = State(initialValue: initialName)
    }

    var body: some View {
        VStack(spacing: 12) {
            TextField("Drive name", text: $name)
                .textFieldStyle(.roundedBorder)
                .autocorrectionDisabled()
                .onSubmit(submit)
            if let failure {
                MakeDriveFailureText(failure: failure)
            }
            HStack(spacing: 8) {
                if making != nil {
                    ProgressView()
                        .controlSize(.small)
                }
                Button(submitTitle, action: submit)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.large)
                    .keyboardShortcut(.defaultAction)
                    .disabled(name.isEmpty || making != nil)
            }
        }
        .disabled(making != nil)
        .onChange(of: name) {
            failure = nil
        }
        .task(id: making) {
            await makeDriveIfAsked()
        }
    }

    private func submit() {
        guard name.isEmpty == false, making == nil else { return }
        failure = nil
        making = name
    }

    private func makeDriveIfAsked() async {
        guard let asked = making else { return }
        let outcome = await model.makeDrive(named: asked)
        // A cancelled run has been replaced, or its window has closed.
        guard Task.isCancelled == false else { return }
        making = nil
        switch outcome {
        case .made(let name): made(name)
        case .failed(let failure): self.failure = failure
        case nil: break
        }
    }
}
