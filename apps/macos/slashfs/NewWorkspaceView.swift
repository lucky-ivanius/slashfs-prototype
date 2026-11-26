import SlashfsKit
import SwiftUI

/// The window "New Workspace…" opens: a name, then Create. The Workspace shows in the menu
/// with no Drives yet, and its maker is its Admin (SPEC §5.8, ADR-0016).
struct NewWorkspaceView: View {
    static let windowID = "new-workspace"

    let model: MenuModel

    @State private var name = ""
    @FocusState private var isFocused: Bool
    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("New Workspace")
                .font(.system(size: 20, weight: .semibold))
                .tracking(-0.3)
                .accessibilityAddTraits(.isHeader)
            Text("Everyone you add reads and changes every Drive in it.")
                .font(.system(size: 13))
                .foregroundStyle(Brand.ash)
                .padding(.top, 6)
            TextField(String(localized: "Name, such as your team’s"), text: $name)
                .modifier(BrandFieldStyle(isFocused: isFocused))
                .focused($isFocused)
                .onSubmit(create)
                .disabled(model.isCreatingWorkspace)
                .padding(.top, 18)
            if let problem = model.workspaceProblem {
                ProblemText(title: problem.title, detail: problem.detail)
                    .padding(.top, 12)
            }
            Spacer(minLength: 20)
            HStack(spacing: 12) {
                Spacer()
                Button("Cancel") { dismissWindow(id: Self.windowID) }
                    .buttonStyle(.outline)
                    .keyboardShortcut(.cancelAction)
                Button(action: create) {
                    BusyLabel(title: String(localized: "Create"), isBusy: model.isCreatingWorkspace)
                }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(model.isCreatingWorkspace || !MenuModel.hasName(name))
            }
        }
        .padding(28)
        .frame(width: 400, height: 230, alignment: .topLeading)
        .background(Brand.ground)
        .foregroundStyle(Brand.ink)
        .tint(Brand.lime)
        .preferredColorScheme(.dark)
        .onAppear {
            name = ""
            model.clearWorkspaceProblem()
            isFocused = true
        }
    }

    private func create() {
        guard !model.isCreatingWorkspace else { return }
        Task {
            if await model.createWorkspace(named: name) {
                dismissWindow(id: Self.windowID)
            }
        }
    }
}
