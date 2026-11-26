import SlashfsKit
import SwiftUI

/// The window "Agents…" opens, for an Admin (SPEC §5.8, ADR-0018): each Agent with its Drives,
/// their access and when it last connected, with Remove. "New Agent…" picks a name, Drives and
/// access, then shows the Agent's token once, with Copy. While the token shows, the window
/// stays out of screenshots and screen sharing, and the model forgets it when the window closes.
struct AgentsView: View {
    static let windowID = "agents"

    let model: MenuModel

    @State private var isMakingAgent = false

    var body: some View {
        Group {
            if let made = model.newAgent {
                TokenPane(model: model, made: made)
            } else if isMakingAgent {
                NewAgentPane(model: model, isShown: $isMakingAgent)
            } else {
                AgentList(model: model, isMakingAgent: $isMakingAgent)
            }
        }
        .padding(28)
        .frame(width: 520, alignment: .topLeading)
        .background(Brand.ground)
        .foregroundStyle(Brand.ink)
        .tint(Brand.lime)
        .preferredColorScheme(.dark)
        .background(WindowSharing(hidesWindow: model.newAgent != nil))
        .onAppear {
            isMakingAgent = false
            model.clearAgentProblem()
            Task { await model.listAgents() }
        }
        .onDisappear {
            model.hideAgentToken()
            isMakingAgent = false
        }
    }
}

/// The Agents, newest first, each with Remove, and "New Agent…".
private struct AgentList: View {
    let model: MenuModel
    @Binding var isMakingAgent: Bool

    @State private var removing: AgentInfo?
    @Environment(\.dismissWindow) private var dismissWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("Agents")
                .font(.system(size: 20, weight: .semibold))
                .tracking(-0.3)
                .accessibilityAddTraits(.isHeader)
            Text("Programs, such as AI agents in a sandbox, that use some of your Drives with a token of their own.")
                .font(.system(size: 13))
                .lineSpacing(2)
                .foregroundStyle(Brand.ash)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 6)
            content
                .padding(.top, 18)
            if let problem = model.agentProblem {
                ProblemText(title: problem.title, detail: problem.detail)
                    .padding(.top, 12)
            }
            HStack(spacing: 12) {
                Button("New Agent…") {
                    model.clearAgentProblem()
                    isMakingAgent = true
                }
                .buttonStyle(.outline)
                .disabled(model.agentDriveOptions.isEmpty)
                Spacer()
                Button("Done") { dismissWindow(id: AgentsView.windowID) }
                    .buttonStyle(.primary)
                    .keyboardShortcut(.defaultAction)
            }
            .padding(.top, 24)
        }
        .confirmationDialog(
            removing.map { String(localized: "Remove \($0.name)?") } ?? "",
            isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }),
            presenting: removing
        ) { agent in
            Button("Remove", role: .destructive) {
                Task { await model.removeAgent(agent) }
            }
            Button("Cancel", role: .cancel) {}
        } message: { _ in
            Text("Its token stops working at once.")
        }
    }

    @ViewBuilder private var content: some View {
        switch model.agents {
        case .notListed, .listing:
            ProgressView().controlSize(.small)
        case .failed(let detail):
            ProblemText(title: String(localized: "Couldn’t list your Agents"), detail: detail)
        case .listed(let agents) where agents.isEmpty:
            Text("No Agents yet.")
                .font(.system(size: 13))
                .foregroundStyle(Brand.ash)
        case .listed(let agents):
            VStack(spacing: 0) {
                ForEach(Array(agents.enumerated()), id: \.element.id) { index, agent in
                    if index > 0 { Hairline() }
                    AgentRow(
                        model: model, agent: agent,
                        isRemoving: model.removingAgents.contains(agent.id)
                    ) { removing = agent }
                }
            }
            .background(Brand.lifted, in: .rect(cornerRadius: 8))
            .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(Brand.hairline, lineWidth: 1) }
        }
    }
}

/// One Agent: its name, its Drives and their access, and when it last connected.
private struct AgentRow: View {
    let model: MenuModel
    let agent: AgentInfo
    let isRemoving: Bool
    let remove: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: agent.name)
                    .font(.system(size: 14, weight: .semibold))
                Text(verbatim: model.drivesLine(of: agent))
                    .font(.system(size: 12))
                    .foregroundStyle(Brand.ink.opacity(0.8))
                    .fixedSize(horizontal: false, vertical: true)
                Text(verbatim: model.lastConnectedLine(of: agent))
                    .font(.system(size: 12))
                    .foregroundStyle(Brand.ash)
            }
            Spacer(minLength: 12)
            Button(action: remove) {
                BusyLabel(title: String(localized: "Remove"), isBusy: isRemoving)
            }
            .buttonStyle(.outline)
            .disabled(isRemoving)
            .accessibilityLabel(Text("Remove \(agent.name)"))
        }
        .padding(14)
        .accessibilityElement(children: .contain)
    }
}

/// "New Agent…": a name, then each Drive with what the Agent may do with it.
private struct NewAgentPane: View {
    let model: MenuModel
    @Binding var isShown: Bool

    /// Each Drive's choice, by Drive ID. A Drive with none is not the Agent's.
    @State private var access: [String: AgentAccess] = [:]
    @State private var name = ""
    @FocusState private var isFocused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("New Agent")
                .font(.system(size: 20, weight: .semibold))
                .tracking(-0.3)
                .accessibilityAddTraits(.isHeader)
            Text("Pick the Drives it may use. It can read everything in each one, and change only the ones set to Read and write.")
                .font(.system(size: 13))
                .lineSpacing(2)
                .foregroundStyle(Brand.ash)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 6)
            TextField(String(localized: "Name, such as CI sandbox"), text: $name)
                .modifier(BrandFieldStyle(isFocused: isFocused))
                .focused($isFocused)
                .disabled(model.isCreatingAgent)
                .padding(.top, 18)
            VStack(spacing: 0) {
                ForEach(Array(model.agentDriveOptions.enumerated()), id: \.element.id) { index, drive in
                    if index > 0 { Hairline() }
                    HStack {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(verbatim: drive.name)
                                .font(.system(size: 13, weight: .medium))
                            if model.groupsByWorkspace,
                                let workspace = model.workspaces.first(where: { $0.id == drive.workspaceId })
                            {
                                Text(verbatim: model.name(of: workspace))
                                    .font(.system(size: 11))
                                    .foregroundStyle(Brand.ash)
                            }
                        }
                        Spacer()
                        Picker(String(localized: "Access to \(drive.name)"), selection: choice(for: drive.id)) {
                            Text("Not used").tag(AgentAccess?.none)
                            Text("Read-only").tag(AgentAccess?.some(.readOnly))
                            Text("Read and write").tag(AgentAccess?.some(.readWrite))
                        }
                        .labelsHidden()
                        .fixedSize()
                        .disabled(model.isCreatingAgent)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                }
            }
            .background(Brand.lifted, in: .rect(cornerRadius: 8))
            .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(Brand.hairline, lineWidth: 1) }
            .padding(.top, 14)
            if let problem = model.agentProblem {
                ProblemText(title: problem.title, detail: problem.detail)
                    .padding(.top, 12)
            }
            HStack(spacing: 12) {
                Spacer()
                Button("Cancel") {
                    model.clearAgentProblem()
                    isShown = false
                }
                .buttonStyle(.outline)
                .keyboardShortcut(.cancelAction)
                Button(action: create) {
                    BusyLabel(title: String(localized: "Make Agent"), isBusy: model.isCreatingAgent)
                }
                .buttonStyle(.primary)
                .keyboardShortcut(.defaultAction)
                .disabled(model.isCreatingAgent || !MenuModel.hasName(name) || access.isEmpty)
            }
            .padding(.top, 24)
        }
        .onAppear {
            name = ""
            access = [:]
            isFocused = true
        }
    }

    private func choice(for id: String) -> Binding<AgentAccess?> {
        Binding(get: { access[id] }, set: { access[id] = $0 })
    }

    private func create() {
        guard !model.isCreatingAgent else { return }
        Task {
            if await model.createAgent(named: name, drives: access) {
                isShown = false
            }
        }
    }
}

/// The new Agent's token, shown this once, with Copy.
private struct TokenPane: View {
    let model: MenuModel
    let made: CreatedAgent

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text("\(made.agent.name) is ready")
                .font(.system(size: 20, weight: .semibold))
                .tracking(-0.3)
                .accessibilityAddTraits(.isHeader)
            Text("Give the sandbox this token as SLASHFS_AGENT_TOKEN. It won’t show again, so copy it now. Anyone with it can use the Agent’s Drives until you remove the Agent.")
                .font(.system(size: 13))
                .lineSpacing(2)
                .foregroundStyle(Brand.ash)
                .fixedSize(horizontal: false, vertical: true)
                .padding(.top, 6)
            Text(verbatim: made.token)
                .font(.system(size: 12, weight: .medium, design: .monospaced))
                .textSelection(.enabled)
                .lineLimit(nil)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(14)
                .background(Brand.lifted, in: .rect(cornerRadius: 8))
                .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(Brand.hairline, lineWidth: 1) }
                .padding(.top, 18)
            HStack(spacing: 12) {
                Button(model.copiedAgentToken ? String(localized: "Copied") : String(localized: "Copy")) {
                    model.copyAgentToken()
                }
                .buttonStyle(.outline)
                .accessibilityLabel(Text("Copy the token"))
                Spacer()
                Button("Done") { model.hideAgentToken() }
                    .buttonStyle(.primary)
                    .keyboardShortcut(.defaultAction)
            }
            .padding(.top, 24)
        }
    }
}
