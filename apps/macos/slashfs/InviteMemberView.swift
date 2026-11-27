import SlashfsKit
import SwiftUI

/// The window "Add Member…" opens, for an Admin: the Workspace, when they are an Admin of
/// several, and the email of the slashfs account to add. It says first that the Member will
/// see the Drives' past versions too (SPEC §5.8, ADR-0016, ADR-0017).
struct AddMemberView: View {
    static let windowID = "add-member"

    let model: MenuModel

    @State private var workspaceID = ""
    @State private var email = ""
    @FocusState private var isFocused: Bool
    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Add Member")
                .font(.system(size: 20, weight: .semibold))
                .tracking(-0.3)
                .accessibilityAddTraits(.isHeader)
            Text(model.memberWarning(for: workspaceID))
                .font(.system(size: 13))
                .lineSpacing(2)
                .foregroundStyle(Brand.ash)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 6)
            if model.memberWorkspaces.count > 1 {
                Picker(String(localized: "Workspace"), selection: $workspaceID) {
                    ForEach(model.memberWorkspaces, id: \.id) { workspace in
                        Text(verbatim: model.name(of: workspace)).tag(workspace.id)
                    }
                }
                .disabled(model.isAddingMember)
                .padding(.top, 18)
            }
            TextField(String(localized: "Email of their slashfs account"), text: $email)
                .modifier(BrandFieldStyle(isFocused: isFocused))
                .focused($isFocused)
                .textContentType(.emailAddress)
                .onSubmit(add)
                .disabled(model.isAddingMember)
                .padding(.top, 18)
            if let problem = model.memberProblem {
                ProblemText(title: problem.title, detail: problem.detail)
                    .padding(.top, 12)
            } else if let added = model.addedMember {
                Label(String(localized: "Added \(added)"), systemImage: "checkmark.circle.fill")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Brand.lime)
                    .padding(.top, 12)
            }
            Spacer(minLength: 20)
            HStack(spacing: 12) {
                Spacer()
                Button("Done") { dismissWindow(id: Self.windowID) }
                    .buttonStyle(.outline)
                    .keyboardShortcut(.cancelAction)
                Button(action: add) {
                    BusyLabel(title: String(localized: "Add"), isBusy: model.isAddingMember)
                }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(model.isAddingMember || !MenuModel.hasName(email) || workspaceID.isEmpty)
            }
        }
        .padding(28)
        .frame(width: 440, height: 320, alignment: .topLeading)
        .background(Brand.ground)
        .foregroundStyle(Brand.ink)
        .tint(Brand.lime)
        .preferredColorScheme(.dark)
        .onAppear {
            email = ""
            workspaceID = model.memberWorkspaces.first?.id ?? ""
            model.clearMemberProblem()
            isFocused = true
        }
    }

    private func add() {
        guard !model.isAddingMember else { return }
        Task {
            if await model.addMember(email: email, to: workspaceID) {
                // Ready for the next one, with the last one's confirmation showing.
                email = ""
            }
        }
    }
}
