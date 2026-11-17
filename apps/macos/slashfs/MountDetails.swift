import SlashfsKit
import SwiftUI

/// A Drive's mount in plain words: whether it is mounted, what it is doing, how much is
/// Pending, and when it last Committed.
struct MountDetails: View {
    let mount: DriveMount

    var body: some View {
        switch mount {
        case .notMounted:
            Text("Not mounted")
                .foregroundStyle(.secondary)
        case .mounted:
            Text("Mounted")
                .foregroundStyle(.secondary)
        case .notAnswering:
            Text("Mounted, but its server isn't answering")
                .foregroundStyle(.secondary)
        case .reporting(_, let status):
            ConditionLabel(condition: status.condition)
            Text("Pending: \(pending(status))")
                .foregroundStyle(.secondary)
            if let commit = status.lastCommit {
                Text("Last Commit: \(commit.date, format: .relative(presentation: .named))")
                    .foregroundStyle(.secondary)
            } else {
                Text("Last Commit: none since it was mounted")
                    .foregroundStyle(.secondary)
            }
        }
    }

    private func pending(_ status: DriveStatus) -> String {
        guard status.isPending else { return String(localized: "nothing") }
        return Int64(clamping: status.pendingBytes).formatted(.byteCount(style: .file))
    }
}
