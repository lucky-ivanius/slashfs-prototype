import SlashfsKit
import SwiftUI

/// The slashfs menu bar App. It wraps the CLI inside its bundle and renders what the CLI
/// reports (ADR-0013).
@main
struct SlashfsApp: App {
    @State private var model = AppModel(
        cli: CLI(executable: .bundledCLI, network: .thisBuild), desktop: .thisMac)

    var body: some Scene {
        MenuBarExtra {
            DrivesMenu(model: model)
        } label: {
            MenuBarLabel(model: model)
        }
        .menuBarExtraStyle(.window)

        Window("slashfs", id: WindowID.onboarding) {
            OnboardingView(model: model)
        }
        .windowResizability(.contentSize)

        Window("New Drive", id: WindowID.newDrive) {
            NewDriveView(model: model)
        }
        .windowResizability(.contentSize)
    }
}
