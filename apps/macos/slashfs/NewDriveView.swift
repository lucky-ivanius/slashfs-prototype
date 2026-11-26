import SlashfsKit
import SwiftUI

/// The window "New Drive…" opens: a name, and the Workspace once the account belongs to a
/// shared one, then Create. The Drive starts toggled on and opens in Finder once it is
/// mounted (SPEC §5.8).
struct NewDriveView: View {
    static let windowID = "new-drive"

    let model: MenuModel

    @State private var name = ""
    @State private var workspaceID = ""
    @FocusState private var isFocused: Bool
    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("New Drive")
                .font(.system(size: 20, weight: .semibold))
                .tracking(-0.3)
                .accessibilityAddTraits(.isHeader)
            Text("It mounts now and opens in Finder.")
                .font(.system(size: 13))
                .foregroundStyle(Brand.ash)
                .padding(.top, 6)
            TextField(String(localized: "Name"), text: $name)
                .modifier(BrandFieldStyle(isFocused: isFocused))
                .focused($isFocused)
                .onSubmit(create)
                .disabled(model.isCreatingDrive)
                .padding(.top, 18)
            if model.groupsByWorkspace {
                Picker(String(localized: "Workspace"), selection: $workspaceID) {
                    ForEach(model.newDriveWorkspaces, id: \.id) { workspace in
                        Text(verbatim: model.name(of: workspace)).tag(workspace.id)
                    }
                }
                .disabled(model.isCreatingDrive)
                .padding(.top, 14)
            }
            if let problem = model.newDriveProblem {
                ProblemText(problem)
                    .padding(.top, 12)
            }
            Spacer(minLength: 20)
            HStack(spacing: 12) {
                Spacer()
                Button("Cancel") { dismissWindow(id: Self.windowID) }
                    .buttonStyle(.outline)
                    .keyboardShortcut(.cancelAction)
                Button(action: create) {
                    BusyLabel(title: String(localized: "Create"), isBusy: model.isCreatingDrive)
                }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(model.isCreatingDrive || !MenuModel.hasName(name))
            }
        }
        .padding(28)
        .frame(width: 400, height: model.groupsByWorkspace ? 270 : 230, alignment: .topLeading)
        .background(Brand.ground)
        .foregroundStyle(Brand.ink)
        .tint(Brand.lime)
        .preferredColorScheme(.dark)
        .onAppear {
            name = ""
            workspaceID = model.newDriveWorkspaces.first?.id ?? ""
            model.clearNewDriveProblem()
            isFocused = true
        }
    }

    private func create() {
        guard !model.isCreatingDrive else { return }
        Task {
            if await model.createDrive(named: name, in: workspaceID.isEmpty ? nil : workspaceID) {
                dismissWindow(id: Self.windowID)
            }
        }
    }
}
