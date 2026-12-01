import SlashfsKit
import SwiftUI

@main
@MainActor
enum Main {
    static func main() {
        LaunchAgent.runHereOrStop()
        SlashfsApp.main()
    }
}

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
