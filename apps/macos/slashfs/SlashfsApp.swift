import SlashfsKit
import SwiftUI

/// The slashfs menu bar app. It runs the Client in its own process, through slashfs-ffi
/// (ADR-0013).
@main
struct SlashfsApp: App {
    @State private var model = MenuModel.forThisBuild()

    var body: some Scene {
        MenuBarExtra {
            MenuContent(model: model)
        } label: {
            MenuBarIcon(model: model)
        }
    }
}
