import SlashfsKit
import SwiftUI

/// One Drive in the menu: its name, whether it mounts at login, and its mount's state.
struct DriveRow: View {
    let name: String
    let mountsAtLogin: Bool
    let mount: DriveMount

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .firstTextBaseline) {
                Text(name)
                    .font(.headline)
                Spacer()
                if mountsAtLogin {
                    Label("Mounts at login", systemImage: "power")
                        .labelStyle(.iconOnly)
                        .foregroundStyle(.secondary)
                        .help("Mounts at login")
                }
            }
            MountDetails(mount: mount)
        }
        .accessibilityElement(children: .combine)
    }
}
