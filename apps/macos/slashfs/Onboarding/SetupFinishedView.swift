import SwiftUI

/// The end of onboarding: slashfs is set up, or the user's Drives are back on this Mac.
struct SetupFinishedView: View {
    let finish: SetupFinish
    let close: () -> Void

    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "checkmark.circle.fill")
                .font(.largeTitle)
                .foregroundStyle(.green)
                .accessibilityHidden(true)
            Text(title)
                .font(.title)
            Text(explanation)
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
        }
        Button("Close", action: close)
            .controlSize(.large)
            .keyboardShortcut(.defaultAction)
    }

    private var title: LocalizedStringResource {
        switch finish {
        case .madeDrive: "slashfs Is Set Up"
        case .recovered: "Your Drives Are on This Mac"
        }
    }

    private var explanation: LocalizedStringResource {
        switch finish {
        case .madeDrive(let name):
            """
            Your Drive “\(name)” is ready, in the slashfs menu. Allow slashfs's notifications, \
            so it can tell you if saved changes ever fail to reach 0G.
            """
        case .recovered:
            """
            Your Master Key is on this Mac now, so your Drives open here. Find them in the \
            slashfs menu. Allow slashfs's notifications, so it can tell you if saved changes \
            ever fail to reach 0G.
            """
        }
    }
}
