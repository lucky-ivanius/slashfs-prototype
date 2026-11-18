import SwiftUI

/// The menu's empty state, for a user with no Drives yet.
struct NoDrivesView: View {
    var body: some View {
        ContentUnavailableView {
            Label("No Drives Yet", systemImage: "externaldrive")
        } description: {
            Text("Make your first Drive with New Drive… below.")
        }
    }
}
