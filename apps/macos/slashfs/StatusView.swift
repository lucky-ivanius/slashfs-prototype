import SlashfsKit
import SwiftUI

/// The mounted Drives, "No Drives mounted", or why the status couldn't be read.
struct StatusView: View {
    let status: StatusState

    var body: some View {
        switch status {
        case .notRead:
            Text("Reading status…")
                .foregroundStyle(.secondary)
        case .read(let drives) where drives.isEmpty:
            Text("No Drives mounted")
                .foregroundStyle(.secondary)
        case .read(let drives):
            ForEach(drives) { drive in
                DriveRow(drive: drive)
            }
        case .failed(let error):
            Label(error.localizedDescription, systemImage: "exclamationmark.triangle")
                .foregroundStyle(.red)
        }
    }
}
