import SlashfsKit
import SwiftUI

/// The slashfs menu bar app. It runs the Client in its own process, through slashfs-ffi
/// (ADR-0013). Besides the menu it has its windows: setting slashfs up, which opens at a
/// launch that needs it, "New Drive…", the wait for uploads before Quit, Sign Out or
/// Remove This Mac, and Settings.
@main
struct SlashfsApp: App {
    @State private var model = MenuModel.forThisBuild()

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

        Window(Text("Uploading"), id: UploadWaitView.windowID) {
            UploadWaitView(model: model)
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
