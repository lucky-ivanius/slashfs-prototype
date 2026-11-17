import SlashfsKit
import SwiftUI

/// Every Drive the user owns, each with its mount's status if it is mounted here; the empty
/// state; or why the Drives couldn't be listed.
struct DriveListView: View {
    let drives: DrivesState
    let status: StatusState

    var body: some View {
        switch drives {
        case .notRead:
            Text("Reading your Drives…")
                .foregroundStyle(.secondary)
        case .read(let drives) where drives.isEmpty:
            NoDrivesView()
        case .read(let drives):
            ForEach(drives) { drive in
                DriveRow(
                    name: drive.name, mountsAtLogin: drive.mountsAtLogin,
                    mount: status.mount(of: drive))
            }
        case .failed(let failure):
            DrivesFailedView(failure: failure)
            // What is mounted can still be shown.
            if case .read(let mounts) = status {
                ForEach(mounts) { mounted in
                    DriveRow(
                        name: mounted.status?.name ?? mounted.mountpoint, mountsAtLogin: false,
                        mount: mounted.mount)
                }
            }
        }
    }
}
