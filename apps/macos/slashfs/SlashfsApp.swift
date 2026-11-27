import SlashfsKit
import SwiftUI

/// Where the app starts. Only one copy runs (SPEC §5.7): before anything touches the
/// Keychain or a mount, a copy that launchd didn't start as the login job hands off to it,
/// and a second copy stops.
@main
@MainActor
enum Main {
    static func main() {
        LaunchAgent.runHereOrStop()
        SlashfsApp.main()
    }
}

/// The slashfs menu bar app. It runs the Client in its own process, through slashfs-ffi
/// (ADR-0013). Besides the menu it has its windows: setting slashfs up, which opens at a
/// launch that needs it, "New Drive…", "New Workspace…", "Invite Member…", "Agents…", the wait
/// for uploads before Quit, Sign
/// Out, logout, restart or shutdown, the Recovery Key, and Settings. The app delegate owns the model, gets
/// it through Quit and logout, and shows a Dock icon while anything is not yet uploaded.
struct SlashfsApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    private var model: MenuModel { delegate.model }

    var body: some Scene {
        MenuBarExtra {
            MenuContent(model: model)
        } label: {
            MenuBarIcon(model: model)
        }

        Window(Text("Set Up slashfs"), id: OnboardingView.windowID) {
            OnboardingView(model: model)
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentSize)
        .defaultPosition(.center)

        Window(Text("New Drive"), id: NewDriveView.windowID) {
            NewDriveView(model: model)
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentSize)
        .defaultPosition(.center)

        Window(Text("New Workspace"), id: NewWorkspaceView.windowID) {
            NewWorkspaceView(model: model)
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentSize)
        .defaultPosition(.center)

        Window(Text("Invite Member"), id: InviteMemberView.windowID) {
            InviteMemberView(model: model)
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentSize)
        .defaultPosition(.center)

        Window(Text("Agents"), id: AgentsView.windowID) {
            AgentsView(model: model)
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentSize)
        .defaultPosition(.center)

        Window(Text("Uploading"), id: UploadWaitView.windowID) {
            UploadWaitView(model: model)
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentSize)
        .defaultPosition(.center)

        Window(Text("Recovery Key"), id: RecoveryKeyView.windowID) {
            RecoveryKeyView(model: model)
        }
        .windowStyle(.hiddenTitleBar)
        .windowResizability(.contentSize)
        .defaultPosition(.center)

        Settings {
            SettingsView(model: model)
        }
        .windowResizability(.contentSize)
    }
}
