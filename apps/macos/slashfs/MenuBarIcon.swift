import SlashfsKit
import SwiftUI

/// The menu bar item's icon, the /fs mark. It is drawn at launch, so it also has the model
/// read whether this Mac is signed in.
struct MenuBarIcon: View {
    let model: MenuModel

    var body: some View {
        Image("MenuBarIcon")
            .accessibilityLabel(Text("slashfs"))
            .task {
                await model.start()
            }
    }
}
