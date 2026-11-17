import SlashfsKit
import SwiftUI

/// What a mounted Drive is doing, in plain words.
struct ConditionLabel: View {
    let condition: DriveCondition

    var body: some View {
        switch condition {
        case .mounted:
            Text("Mounted")
                .foregroundStyle(.secondary)
        case .committing:
            Label("Committing…", systemImage: "arrow.up.circle")
                .foregroundStyle(.secondary)
        case .readOnly:
            Label("Read-only: another Mac is writing", systemImage: "lock")
                .foregroundStyle(.secondary)
        case .retrying(let error):
            Label("Last Commit failed, trying again: \(error)", systemImage: "arrow.clockwise")
                .foregroundStyle(.orange)
        case .blocked(let reason):
            Label("Commits stopped: \(reason)", systemImage: "exclamationmark.triangle")
                .foregroundStyle(.orange)
        }
    }
}
