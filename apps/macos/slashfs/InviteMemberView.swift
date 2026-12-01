import SlashfsKit
import SwiftUI

struct InviteMemberView: View {
    static let windowID = "invite-member"

    let model: MenuModel

    @State private var workspaceID = ""
    @State private var email = ""
    @FocusState private var isFocused: Bool
    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Invite Member")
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
                .disabled(model.isInvitingMember)
                .padding(.top, 18)
            }
            TextField(String(localized: "Email they sign in to slashfs with"), text: $email)
                .modifier(BrandFieldStyle(isFocused: isFocused))
                .focused($isFocused)
                .textContentType(.emailAddress)
                .onSubmit(invite)
                .disabled(model.isInvitingMember)
                .padding(.top, 18)
            if let problem = model.memberProblem {
                ProblemText(title: problem.title, detail: problem.detail)
                    .padding(.top, 12)
            } else if let invited = model.invitedMember {
                Label(
                    String(localized: "Invitation sent to \(invited)"),
                    systemImage: "checkmark.circle.fill")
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
                Button(action: invite) {
                    BusyLabel(title: String(localized: "Invite"), isBusy: model.isInvitingMember)
                }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(model.isInvitingMember || !MenuModel.hasName(email) || workspaceID.isEmpty)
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

    private func invite() {
        guard !model.isInvitingMember else { return }
        Task {
            if await model.inviteMember(email: email, to: workspaceID) {
                email = ""
            }
        }
    }
}
