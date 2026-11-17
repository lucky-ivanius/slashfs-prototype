import SlashfsKit
import SwiftUI

/// One mounted Drive in the menu: its name, Pending bytes and last Commit.
struct DriveRow: View {
    let drive: MountedDrive

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            if let status = drive.status {
                Text(status.name)
                    .font(.headline)
                Text("Pending: \(pending(status))")
                    .foregroundStyle(.secondary)
                if let commit = status.lastCommit {
                    Text("Last Commit: \(commit.date, format: .relative(presentation: .named))")
                        .foregroundStyle(.secondary)
                } else {
                    Text("Last Commit: none since it was mounted")
                        .foregroundStyle(.secondary)
                }
            } else {
                Text(drive.mountpoint)
                    .font(.headline)
                Text("Mounted, but its server isn't answering")
                    .foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .combine)
    }

    private func pending(_ status: DriveStatus) -> String {
        guard status.isPending else { return String(localized: "nothing") }
        return Int64(clamping: status.pendingBytes).formatted(.byteCount(style: .file))
    }
}
