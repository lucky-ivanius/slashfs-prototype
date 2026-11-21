import SlashfsKit
import SwiftUI

/// The Settings window: this Mac, with "Remove This Mac…", Launch at login, and About
/// (SPEC §5.7, §5.8). Each setting is a hairline row, so the update setting joins as a row
/// of its own.
struct SettingsView: View {
    let model: MenuModel

    @State private var isWarning = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingsRow(title: String(localized: "This Mac"), detail: model.thisMacLine) {
                Button(String(localized: "Remove This Mac…")) { isWarning = true }
                    .buttonStyle(.outline)
                    .disabled(!model.canRemoveThisMac)
            }
            if let title = model.removeThisMacProblemLines.first {
                ProblemText(title: title, detail: model.removeThisMacProblemLines.dropFirst().first)
                    .padding(.bottom, 16)
            }
            SettingsRow(title: String(localized: "Launch at login"), detail: model.launchAtLoginDetail) {
                Toggle(
                    String(localized: "Launch at login"),
                    isOn: Binding(
                        get: { model.launchAtLogin != .off },
                        set: { model.setLaunchAtLogin($0) })
                )
                .toggleStyle(.switch)
                .labelsHidden()
            }
            if model.launchAtLogin == .needsApproval {
                Button(String(localized: "Open Login Items…")) { model.openLoginItems() }
                    .buttonStyle(.outline)
                    .padding(.bottom, 16)
            }
            if let title = model.launchAtLoginProblemLines.first {
                ProblemText(title: title, detail: model.launchAtLoginProblemLines.dropFirst().first)
                    .padding(.bottom, 16)
            }
            SettingsRow(title: "slashfs", detail: Self.version) {
                EmptyView()
            } leading: {
                Image(.logo)
                    .resizable()
                    .scaledToFit()
                    .frame(width: 28, height: 28)
                    .accessibilityHidden(true)
            }
            Hairline()
        }
        .padding(.horizontal, 28)
        .padding(.vertical, 24)
        .frame(width: 460, alignment: .topLeading)
        .background(Brand.ground)
        .foregroundStyle(Brand.ink)
        .tint(Brand.lime)
        .preferredColorScheme(.dark)
        // The user may have changed it in System Settings meanwhile.
        .onAppear { model.refreshLaunchAtLogin() }
        .alert(
            Text(model.removeThisMacWarning.title), isPresented: $isWarning,
            presenting: model.removeThisMacWarning
        ) { warning in
            Button(warning.confirm, role: .destructive) {
                Task { await model.removeThisMac() }
            }
            Button(warning.cancel, role: .cancel) {}
        } message: { warning in
            Text(warning.message)
        }
    }

    /// This build's version, such as "Version 0.1.0 (1)".
    private static var version: String {
        let info = Bundle.main.infoDictionary ?? [:]
        return MenuModel.version(
            info["CFBundleShortVersionString"] as? String ?? "?",
            build: info["CFBundleVersion"] as? String ?? "?")
    }
}

/// A setting: a hairline above, its title and detail, and its control at the trailing edge.
private struct SettingsRow<Control: View, Leading: View>: View {
    let title: String
    let detail: String
    @ViewBuilder var control: Control
    @ViewBuilder var leading: Leading

    var body: some View {
        HStack(spacing: 12) {
            leading
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: title)
                    .font(.system(size: 14, weight: .semibold))
                Text(verbatim: detail)
                    .font(.system(size: 13))
                    .foregroundStyle(Brand.ash)
                    .lineLimit(1)
                    .truncationMode(.tail)
            }
            .accessibilityElement(children: .combine)
            Spacer(minLength: 16)
            control
        }
        .frame(minHeight: 44)
        .padding(.vertical, 16)
        .overlay(alignment: .top) { Hairline() }
    }
}

extension SettingsRow where Leading == EmptyView {
    init(title: String, detail: String, @ViewBuilder control: () -> Control) {
        self.init(title: title, detail: detail, control: control, leading: { EmptyView() })
    }
}
